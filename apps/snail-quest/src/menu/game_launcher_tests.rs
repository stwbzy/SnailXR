use std::sync::Arc;
use std::time::Instant;

use super::*;

const HEAD: RigidPose = RigidPose {
    position: [0.0, 1.6, 0.0],
    orientation: [0.0, 0.0, 0.0, 1.0],
};
const DT: f32 = 1.0 / 72.0;

fn turned(yaw_deg: f32) -> RigidPose {
    RigidPose {
        orientation: geometry::yaw_rotation(yaw_deg.to_radians()),
        ..HEAD
    }
}

fn game(app_id: u32, name: &str, minutes_ago: u32) -> Game {
    Game {
        app_id,
        name: name.to_owned(),
        minutes_ago,
        icon_hash: 0,
        icon: None,
    }
}

fn games() -> Vec<Game> {
    vec![
        game(438_100, "VRChat", 11),
        game(3_157_090, "Basis Labs", 130),
        game(546_560, "Half-Life: Alyx", 9000),
    ]
}

fn view(connection: u32, count: usize) -> GamesView {
    GamesView {
        revision: u64::from(connection) * 100,
        connection,
        listed_at: Some(Instant::now()),
        games: games()[..count].to_vec(),
        ..GamesView::default()
    }
}

const FRAME: LauncherInput = LauncherInput {
    head: Some(HEAD),
    worn: true,
    free: true,
    taken: false,
    skip: false,
    distance: DISTANCE_M,
    pixels: [None; 2],
    trigger_rising: [false; 2],
    trigger_held: false,
    painted: true,
    reduce_motion: false,
    dt: DT,
};

/// The launcher on the frame loop, with its picture always up to date.
struct Rig(Launcher);

impl Rig {
    fn connected(count: usize) -> Self {
        let mut launcher = Launcher::new(true);
        launcher.set_view(view(1, count));
        Self(launcher)
    }

    fn face(&self) -> Face {
        self.0.face(false, Language::Spanish)
    }

    fn step(&mut self, frame: &LauncherInput) -> LauncherOutput {
        let face = self.face();
        self.0.step(frame, Some(&face))
    }

    fn run(&mut self, frame: &LauncherInput, seconds: f32) {
        for _ in 0..(seconds / DT).round() as usize {
            self.step(frame);
        }
    }

    fn placed(&self) -> Option<Placed> {
        self.0.placed(&self.face(), false)
    }

    /// Points at the middle of `button` with the right hand.
    fn aim(&self, button: Button, press: bool) -> LauncherInput {
        let face = self.face();
        let capsule = capsule(&face);
        let rect = match (button, face.state) {
            (Button::Close, _) => close_rect(capsule),
            (Button::Game(_), FaceState::Failed(..)) => retry_rect(capsule),
            (Button::Game(index), _) => icon_rect(capsule, index),
        };
        let center = rect.center();
        LauncherInput {
            pixels: [None, Some([center.x, center.y])],
            trigger_rising: [false, press],
            trigger_held: press,
            ..FRAME
        }
    }
}

#[test]
fn it_shows_once_per_connection_for_twenty_seconds() {
    let mut rig = Rig::connected(3);
    rig.run(&FRAME, 0.5);
    assert!((rig.placed().unwrap().opacity - 1.0).abs() < 1e-3);
    rig.run(&FRAME, 14.0);
    assert_eq!(rig.face().closes_in, None);
    rig.run(&FRAME, 2.0);
    assert_eq!(rig.face().closes_in, Some(4), "16.5 s in");
    rig.run(&FRAME, 3.3);
    assert!(rig.placed().is_some(), "19.8 s in");
    rig.run(&FRAME, 0.6);
    assert!(rig.placed().is_none());
    // The PC sends the list again on the same connection: not again.
    let mut again = view(1, 3);
    again.revision += 1;
    rig.0.set_view(again);
    rig.run(&FRAME, 1.0);
    assert!(!rig.0.is_active());
    rig.0.set_view(view(2, 3));
    rig.run(&FRAME, 1.0);
    assert!(rig.placed().is_some(), "reconnected");
}

#[test]
fn closing_a_vr_game_never_brings_it_up() {
    let mut rig = Rig(Launcher::new(true));
    rig.0.set_view(GamesView {
        vr_active: true,
        ..view(1, 2)
    });
    assert!(!rig.0.is_active());
    rig.0.set_view(view(1, 2));
    assert!(!rig.0.is_active(), "that game was closed");
    // The first list may come empty, before the PC has read the games.
    rig.0.set_view(view(2, 0));
    assert!(!rig.0.is_active());
    rig.0.set_view(view(2, 1));
    assert!(rig.0.is_active());
    // One that starts while it is up takes it away.
    rig.run(&FRAME, 1.0);
    rig.0.set_view(GamesView {
        vr_active: true,
        ..view(2, 1)
    });
    rig.run(&FRAME, 0.3);
    assert!(rig.placed().is_none());
}

#[test]
fn it_waits_for_icons_a_worn_headset_and_a_free_view() {
    let mut launcher = Launcher::new(true);
    let mut pending = view(1, 1);
    pending.games[0].icon_hash = 7;
    launcher.set_view(pending.clone());
    let mut rig = Rig(launcher);
    let away = LauncherInput {
        worn: false,
        ..FRAME
    };
    rig.run(&away, 300.0);
    rig.run(&FRAME, 1.0);
    assert!(rig.placed().is_none(), "its icon is on its way");
    pending.games[0].icon = Some(Arc::from([1_u8].as_slice()));
    pending.revision += 1;
    rig.0.set_view(pending);
    rig.run(&FRAME, 0.5);
    assert!(rig.placed().is_some());

    let menu = LauncherInput {
        taken: true,
        free: false,
        ..FRAME
    };
    let mut rig = Rig::connected(1);
    rig.run(&menu, 30.0);
    rig.run(&FRAME, 0.5);
    assert!(rig.placed().is_some(), "after the menu");
    rig.run(&menu, 0.3);
    assert!(!rig.0.is_active(), "the menu takes its place");
    let mut rig = Rig::connected(1);
    rig.run(&menu, 61.0);
    assert!(!rig.0.is_active(), "too late to be news");
    let mut rig = Rig::connected(1);
    rig.step(&LauncherInput {
        skip: true,
        ..FRAME
    });
    assert!(!rig.0.is_active(), "not while sleeping");
}

#[test]
fn the_laser_stops_the_clock_and_names_the_game() {
    let mut rig = Rig::connected(3);
    rig.run(&FRAME, 17.0);
    assert!(rig.face().closes_in.is_some());
    let over = rig.aim(Button::Game(2), false);
    assert!(rig.step(&over).entered[1]);
    assert!(!rig.step(&over).entered[1], "one tick per button");
    let face = rig.face();
    assert_eq!((face.captioned, face.closes_in), (2, None));
    assert_eq!(face.hovered, Some(Button::Game(2)));
    rig.run(&over, 60.0);
    rig.run(&FRAME, 2.0);
    assert!(rig.placed().is_some());
    rig.run(&FRAME, 1.5);
    assert!(rig.placed().is_none());
}

#[test]
fn a_press_opens_the_game_and_a_failure_can_be_retried() {
    let mut rig = Rig::connected(2);
    let press = rig.aim(Button::Game(1), true);
    rig.step(&press);
    assert_eq!(rig.step(&press).launch, None, "still coming up");
    rig.run(&FRAME, 0.5);
    assert_eq!(rig.step(&press).launch, Some((3_157_090, 1)));

    let mut opening = view(1, 2);
    opening.launch = GameLaunchState::Opening(3_157_090);
    rig.0.set_view(opening.clone());
    assert_eq!(rig.face().state, FaceState::Opening(1));
    rig.run(&FRAME, 80.0);
    assert!(rig.placed().is_some(), "stays while the game opens");
    let other = rig.aim(Button::Game(0), true);
    assert_eq!(rig.step(&other).launch, None, "one at a time");

    opening.launch = GameLaunchState::Failed(3_157_090, GameLaunchFailure::NotInVr);
    rig.0.set_view(opening.clone());
    let failed = rig.face();
    assert_eq!(
        failed.state,
        FaceState::Failed(1, GameLaunchFailure::NotInVr)
    );
    let retry = rig.aim(Button::Game(1), true);
    assert_eq!(rig.step(&retry).launch, Some((3_157_090, 1)));
    let close = rig.aim(Button::Close, true);
    assert_eq!(rig.step(&close).closed_by, Some(1));
    rig.run(&FRAME, 0.3);
    assert!(!rig.0.is_active());

    // A failure from before this panel is not news.
    let mut late = Rig(Launcher::new(true));
    opening.connection = 2;
    late.0.set_view(opening);
    late.run(&FRAME, 0.5);
    assert_eq!(late.face().state, FaceState::Idle);
}

#[test]
fn it_stays_put_then_glides_once_and_stops() {
    let mut rig = Rig::connected(3);
    rig.run(&FRAME, 0.5);
    let start = rig.placed().unwrap().pose;
    let look = |yaw: f32| LauncherInput {
        head: Some(turned(yaw)),
        ..FRAME
    };
    rig.run(&look(17.0), 3.0);
    assert_eq!(
        rig.placed().unwrap().pose,
        start,
        "within reach of the eyes"
    );
    rig.run(&look(40.0), 0.2);
    rig.run(&look(0.0), 1.0);
    assert_eq!(rig.placed().unwrap().pose, start, "only a glance");

    rig.run(&look(40.0), 0.3);
    let mut last = rig.placed().unwrap().pose.position;
    let mut nearest = f32::MAX;
    for _ in 0..40 {
        rig.step(&look(40.0));
        let pose = rig.placed().unwrap().pose.position;
        // Towards the left (-X), never back.
        assert!(pose[0] <= last[0] + 1e-5);
        nearest = nearest.min(geometry::length(geometry::sub(pose, HEAD.position)));
        last = pose;
    }
    assert!(nearest > DISTANCE_M - 0.01, "{nearest}");
    let arrived = rig.placed().unwrap().pose;
    rig.run(&look(45.0), 2.0);
    assert_eq!(rig.placed().unwrap().pose, arrived, "at rest again");

    let to_eyes = geometry::normalize(geometry::sub(HEAD.position, rig_center(&rig))).unwrap();
    let normal = geometry::rotate(arrived.orientation, [0.0, 0.0, 1.0]);
    assert!(geometry::dot(to_eyes, normal) > 0.999, "faces the eyes");
}

/// Middle of the capsule, without the ×.
fn rig_center(rig: &Rig) -> Vec3 {
    let Phase::Shown(shown) = &rig.0.phase else {
        panic!("not shown");
    };
    shown.follow.pose.position
}

#[test]
fn it_sits_below_the_gaze_also_lying_down_and_follows_a_walk() {
    let below = |head: RigidPose| {
        let gaze = geometry::rotate(head.orientation, [0.0, 0.0, -1.0]);
        let to = geometry::sub(place(head, DISTANCE_M).position, head.position);
        assert!((geometry::length(to) - DISTANCE_M).abs() < 1e-3);
        geometry::angle_between(gaze, to).to_degrees()
    };
    assert!((below(HEAD) - 14.0).abs() < 0.1);
    let lying = RigidPose {
        position: [0.0, 0.5, 0.0],
        orientation: geometry::from_axes([-1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]),
    };
    assert!((below(lying) - 14.0).abs() < 0.1);

    let mut rig = Rig::connected(1);
    rig.run(&FRAME, 0.5);
    let start = rig_center(&rig);
    let at = |x: f32| LauncherInput {
        head: Some(RigidPose {
            position: [x, 1.6, 0.0],
            ..HEAD
        }),
        ..FRAME
    };
    rig.run(&at(0.2), 2.0);
    assert_eq!(rig_center(&rig), start);
    rig.run(&at(0.3), 2.0);
    let moved = geometry::sub(rig_center(&rig), start);
    assert!((moved[0] - 0.3).abs() < 1e-3, "{moved:?}");
}

#[test]
fn it_never_moves_under_the_laser_or_a_held_trigger() {
    let mut rig = Rig::connected(3);
    rig.run(&FRAME, 0.5);
    let start = rig.placed().unwrap().pose;
    let mut pointed = rig.aim(Button::Game(0), false);
    pointed.head = Some(turned(50.0));
    rig.run(&pointed, 3.0);
    assert_eq!(rig.placed().unwrap().pose, start);
    let dragging = LauncherInput {
        head: Some(turned(50.0)),
        trigger_held: true,
        ..FRAME
    };
    rig.run(&dragging, 3.0);
    assert_eq!(rig.placed().unwrap().pose, start);
}

#[test]
fn a_big_turn_and_reduced_motion_fade_instead_of_crossing_the_view() {
    for (yaw, reduce_motion) in [(120.0, false), (30.0, true)] {
        let mut rig = Rig::connected(3);
        rig.run(&FRAME, 0.5);
        let start = rig_center(&rig);
        let frame = LauncherInput {
            head: Some(turned(yaw)),
            reduce_motion,
            ..FRAME
        };
        let mut darkest = 1.0_f32;
        for _ in 0..72 {
            rig.step(&frame);
            let placed = rig.placed().unwrap();
            darkest = darkest.min(placed.opacity);
            let here = rig_center(&rig);
            let there = place(turned(yaw), DISTANCE_M).position;
            assert!(
                [start, there].contains(&here),
                "seen on the way at {here:?}"
            );
        }
        assert!(darkest < 0.1, "{darkest}");
        assert!(rig.placed().unwrap().opacity > 0.99);
        assert_ne!(rig_center(&rig), start);
    }
}

#[test]
fn a_near_screen_brings_it_nearer_at_the_same_apparent_size() {
    assert_eq!(distance_for(None), DISTANCE_M);
    assert_eq!(distance_for(Some(2.0)), DISTANCE_M);
    let near = distance_for(Some(0.8));
    assert!(near < 0.7);
    let width = |distance: f32| {
        let mut rig = Rig::connected(2);
        rig.run(&LauncherInput { distance, ..FRAME }, 0.5);
        rig.placed().unwrap().size[0] / distance
    };
    assert!((width(near) - width(DISTANCE_M)).abs() < 1e-4);
}

#[test]
fn a_ray_finds_what_is_drawn() {
    let mut rig = Rig::connected(3);
    rig.run(&FRAME, 0.5);
    let (face, placed) = (rig.face(), rig.placed().unwrap());
    let hit_at = |x: f32, y: f32| {
        let used = face.used_width();
        let local = [
            (x / used - 0.5) * placed.size[0],
            (0.5 - y / PANEL_HEIGHT as f32) * placed.size[1],
            0.0,
        ];
        let point = geometry::add(
            placed.pose.position,
            geometry::rotate(placed.pose.orientation, local),
        );
        let ray = geometry::normalize(geometry::sub(point, HEAD.position)).unwrap();
        placed.hit(&face, HEAD.position, ray).map(|(_, px)| px)
    };
    let capsule = capsule(&face);
    for (button, rect) in [
        (Button::Game(0), icon_rect(capsule, 0)),
        (Button::Game(2), icon_rect(capsule, 2)),
        (Button::Close, close_rect(capsule)),
    ] {
        let center = rect.center();
        let px = hit_at(center.x, center.y).unwrap();
        assert!((px[0] - center.x).abs() < 0.1 && (px[1] - center.y).abs() < 0.1);
        assert_eq!(button_at(&face, px), Some(button));
    }
    // On the glass but on no button, and on the shadow.
    let text = hit_at(capsule.right() - 60.0, capsule.center().y).unwrap();
    assert_eq!(button_at(&face, text), None);
    assert_eq!(hit_at(capsule.x + 40.0, 4.0), None);
}

#[test]
fn every_panel_fits_the_texture() {
    for count in 1..=MAX_GAMES {
        for state in [
            FaceState::Idle,
            FaceState::Failed(0, GameLaunchFailure::NotInVr),
        ] {
            let face = Face {
                games: games()[..count].to_vec(),
                state,
                ..Face::default()
            };
            assert!(face.used_width() <= PANEL_WIDTH as f32, "{count} {state:?}");
            assert!(capsule(&face).bottom() + 16.0 <= PANEL_HEIGHT as f32);
        }
    }
}

#[test]
fn the_time_since_the_last_game_is_told_in_the_largest_unit() {
    let ago = |minutes| played_ago(minutes, Language::Spanish);
    assert_eq!(ago(0), "Ahora mismo");
    assert_eq!(ago(59), "Hace 59 min");
    assert_eq!(ago(60), "Hace 1 h");
    assert_eq!(ago(1439), "Hace 23 h");
    assert_eq!(ago(1440), "Hace 1 día");
    assert_eq!(ago(9000), "Hace 6 días");
    assert_eq!(played_ago(3000, Language::English), "2 days ago");
}

fn png_of(side: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, side, side);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = (0..side * side)
        .flat_map(|i| pixel(i % side, i / side))
        .collect();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&data).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn icons_are_decoded_shrunk_and_a_broken_one_is_left_out() {
    let solid = decode_icon(&png_of(192, |_, _| [200, 100, 0, 255]), 1, ICON_SIDE).unwrap();
    assert!(!solid.see_through);
    assert!(solid.pixels.iter().all(|p| *p == [200, 100, 0, 255]));
    let small = decode_icon(&png_of(64, |_, _| [9, 9, 9, 255]), 1, ICON_SIDE).unwrap();
    assert_eq!(small.pixels.len(), ICON_SIDE * ICON_SIDE);
    // Half of each pair of columns is clear: half covered, not darkened.
    let half = decode_icon(
        &png_of(192, |x, _| [255, 255, 255, (x % 2 * 255) as u8]),
        1,
        ICON_SIDE,
    )
    .unwrap();
    assert!(half.see_through);
    assert!(half.pixels.iter().all(|p| *p == [128; 4]));
    assert!(decode_icon(b"not a picture", 1, ICON_SIDE).is_none());
    assert!(decode_icon(&png_of(8, |_, _| [0; 4]), 1, ICON_SIDE).is_none());
}

/// Set `SNAIL_DUMP_VISION_RGBA_DIR` to look at the pictures, and
/// `SNAIL_GAME_ICONS` to a folder with `0.png`, `1.png`… for real icons.
#[test]
fn every_state_paints() {
    let mut fonts = Fonts::with_set(snail_ui::Appearance::Nacar.font_category().set()).unwrap();
    let mut icons = IconCache::default();
    let mut games = games();
    for (index, game) in games.iter_mut().enumerate() {
        let picture = std::env::var("SNAIL_GAME_ICONS")
            .ok()
            .and_then(|dir| std::fs::read(format!("{dir}/{index}.png")).ok());
        if let Some(png) = picture {
            game.icon_hash = index as u64 + 1;
            game.icon = Some(png.into());
        }
    }
    let base = Face {
        games,
        language: Language::Spanish,
        ..Face::default()
    };
    let one = Face {
        games: base.games[..1].to_vec(),
        ..base.clone()
    };
    let faces = [
        ("three", base.clone()),
        ("one", one),
        (
            "two_hover",
            Face {
                games: base.games[..2].to_vec(),
                hovered: Some(Button::Game(1)),
                captioned: 1,
                ..base.clone()
            },
        ),
        (
            "letter_hover_close",
            Face {
                hovered: Some(Button::Close),
                captioned: 2,
                closes_in: Some(4),
                ..base.clone()
            },
        ),
        (
            "opening",
            Face {
                state: FaceState::Opening(1),
                ..base.clone()
            },
        ),
        (
            "failed",
            Face {
                state: FaceState::Failed(2, GameLaunchFailure::NotInVr),
                hovered: Some(Button::Game(2)),
                ..base.clone()
            },
        ),
        (
            "failed_en",
            Face {
                state: FaceState::Failed(0, GameLaunchFailure::OtherGame),
                language: Language::English,
                glass_blur: true,
                ..base
            },
        ),
    ];
    for (name, face) in faces {
        let canvas = paint(&mut fonts, &mut icons, &face);
        let center = capsule(&face).center();
        assert!(canvas.pixel(center.x as u32, 24)[3] > 120, "{name}");
        // Nothing reaches the edge of the texture or past the crop.
        let used = face.used_width() as u32;
        for x in used..PANEL_WIDTH {
            assert_eq!(canvas.pixel(x, PANEL_HEIGHT / 2), [0; 4], "{name}");
        }
        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                format!("{dir}/launcher_{name}.rgba"),
                vision::encode_rgba_dump(&canvas),
            );
        }
    }
}

#[test]
fn switched_off_it_stays_away_until_the_next_connection() {
    let mut off = Launcher::new(false);
    off.set_view(view(1, 3));
    assert!(!off.is_active());
    off.set_enabled(true);
    off.set_view(view(1, 2));
    assert!(!off.is_active(), "this connection had its turn");
    off.set_view(view(2, 3));
    assert!(off.is_active());
    off.set_enabled(false);
    assert!(!off.is_active());
}

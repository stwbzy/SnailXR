use snail_core::{ClockDomain, ControllerInputSnapshot, TimestampNs};

use super::*;
use crate::settings::{MenuHold, QuestSettings};

/// The right stick click: the menu gesture.
const B: u16 = touch_plus_buttons::THUMBSTICK_CLICK as u16;

fn overlay(hold_seconds: f32) -> MenuOverlay {
    overlay_with(hold_seconds, QuestSettings::default())
}

fn overlay_with(hold_seconds: f32, settings: QuestSettings) -> MenuOverlay {
    MenuOverlay::new(MenuSetup {
        settings: QuestSettings {
            menu_hold: MenuHold::from_seconds(hold_seconds).unwrap(),
            ..settings
        },
        settings_dir: None,
        links: None,
        open_at_start: false,
        battery: None,
    })
    .unwrap()
}

fn input(ms: u64, right_buttons: u16, trigger: f32) -> OverlayFrameInput {
    // Head at 1.6 m looking down -Z; right controller aiming at the panel.
    OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [
            None,
            Some(RigidPose {
                position: [0.2, 1.3, -0.3],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
        ],
        inputs: [
            Some(ControllerInputSnapshot::ZERO),
            Some(ControllerInputSnapshot {
                buttons_pressed: right_buttons,
                buttons_touched: right_buttons,
                trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0, 120.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    }
}

fn step(menu: &mut MenuOverlay, frame: &OverlayFrameInput) -> OverlayFrameOutput {
    let mut output = OverlayFrameOutput {
        forwarded_inputs: frame.inputs,
        ..OverlayFrameOutput::default()
    };
    menu.frame(frame, &mut output);
    output
}

fn layers(output: &OverlayFrameOutput) -> Vec<usize> {
    output.quads.iter().map(|quad| quad.layer).collect()
}

/// Lying on the back at 0.5 m: the face looks up (+Y), the top of the
/// head points toward -Z.
fn lying_on_the_back(mut frame: OverlayFrameInput) -> OverlayFrameInput {
    frame.head = Some(RigidPose {
        position: [0.0, 0.5, 0.0],
        orientation: geometry::from_axes([-1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]),
    });
    frame
}

fn near(a: [f32; 3], b: [f32; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-3)
}

#[test]
fn menu_opens_where_the_user_looks_lying_on_the_back() {
    let mut menu = overlay(3.0);
    let mut output = OverlayFrameOutput::default();
    menu.open(&lying_on_the_back(input(0, 0, 0.0)), &mut output);
    let pose = menu.panel_pose;
    // On the ceiling, nudged toward the chin, facing down at the eyes.
    assert!(
        near(pose.position, [0.0, 0.5 + PANEL_DISTANCE, PANEL_DROP]),
        "{pose:?}"
    );
    assert!(near(
        geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]),
        [0.0, -1.0, 0.0]
    ));
    assert!(near(
        geometry::rotate(pose.orientation, geometry::UP),
        [0.0, 0.0, -1.0]
    ));

    // Pointing up from the lying pose hits the ceiling panel and places CURSOR + BEAM.
    let mut pointing = lying_on_the_back(input(10, 0, 0.0));
    pointing.aim[RIGHT] = pointing.head;
    let frame_out = step(&mut menu, &pointing);
    let cursor = frame_out
        .quads
        .iter()
        .find(|quad| quad.layer == CURSOR)
        .expect("laser hits ceiling panel");
    assert!(cursor.pose.position[1] > 1.5, "{:?}", cursor.pose);
    assert!(frame_out.quads.iter().any(|quad| quad.layer == BEAM));

    // Upright, the menu still opens on the horizon as before.
    let mut menu = overlay(3.0);
    menu.open(&input(0, 0, 0.0), &mut output);
    let head = input(0, 0, 0.0).head.unwrap();
    assert_eq!(
        menu.panel_pose,
        geometry::place_in_front(head, PANEL_DISTANCE, PANEL_DROP)
    );
}

#[test]
fn a_left_hand_pinch_facing_the_face_toggles_the_monitor() {
    let mut menu = overlay(3.0);
    // Left palm (wrist -Y) turned to +Z, 40 cm in front of the head.
    let frame = |ms: u64, pinch: u8| {
        let mut frame = input(ms, 0, 0.0);
        let eighth = std::f32::consts::FRAC_PI_4;
        let hand = snail_core::HandTrackingHand {
            flags: snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID,
            pinch_strength: [pinch, 0, 0, 0],
            wrist_position: [0.0, 1.6, -0.4],
            wrist_orientation: [(-eighth).sin(), 0.0, 0.0, eighth.cos()],
            ..snail_core::HandTrackingHand::default()
        };
        frame.optical_hands[LEFT] = Some(hand);
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger: f32::from(pinch) / 255.0,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    step(&mut menu, &frame(0, 0));
    let closing = step(&mut menu, &frame(10, 255));
    assert!(closing.pinch_claimed[LEFT] && !menu.vr_desktop_open);
    step(&mut menu, &frame(400, 255));
    assert!(menu.vr_desktop_open);
    step(&mut menu, &frame(800, 255));
    assert!(menu.vr_desktop_open, "one toggle per pinch");
    step(&mut menu, &frame(900, 0));
    step(&mut menu, &frame(1_000, 255));
    step(&mut menu, &frame(1_400, 255));
    assert!(!menu.vr_desktop_open);
}

#[test]
fn menu_tap_opens_the_screen_where_the_user_looks_lying_on_the_back() {
    let mut menu = overlay(3.0);
    let lying = |ms: u64, left: u16| {
        let mut frame = lying_on_the_back(input(ms, 0, 0.0));
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            buttons_pressed: left,
            buttons_touched: left,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    for (ms, left) in [(0, MENU), (60, 0)] {
        step(&mut menu, &lying(ms, left));
    }
    assert!(menu.vr_desktop_open);
    let pose = menu.vr_desktop_pose;
    assert!(
        near(
            pose.position,
            [
                0.0,
                0.5 + VR_DESKTOP_DEFAULT_DISTANCE,
                VR_DESKTOP_DEFAULT_DROP
            ]
        ),
        "{pose:?}"
    );
    // Faces the eyes (from just below their line), upright like the head.
    let normal = geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]);
    assert!(normal[1] < -0.99, "{normal:?}");
    assert!(geometry::rotate(pose.orientation, geometry::UP)[2] < -0.99);

    // Keyboard and bubble stay anchored beneath the ceiling monitor (toward the chin).
    let anchor = KeyboardAnchor::below_quad(pose, menu.vr_desktop_size);
    assert!(anchor.kbd_pose.position[2] > pose.position[2]);
    assert!(anchor.bubble_pose.position[2] > pose.position[2]);
    assert!(geometry::rotate(anchor.kbd_pose.orientation, [0.0, 0.0, 1.0])[1] < -0.5);

    // The watch's Monitor button produces the exact same ceiling pose.
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(true);
    let mut watch_menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let mut watch_out = OverlayFrameOutput::default();
    watch_menu.press_monitor(&lying(0, 0), true, &mut watch_out);
    assert!(watch_menu.vr_desktop_open);
    assert_eq!(watch_menu.vr_desktop_pose, pose);
    watch_out = OverlayFrameOutput::default();
    watch_menu.press_monitor(&lying(100, 0), true, &mut watch_out);
    assert!(
        !watch_menu.vr_desktop_open,
        "pressing Monitor a second time closes the in-VR desktop"
    );

    // Closing and reopening with the head turned recentres again.
    for (ms, left) in [(1_000, MENU), (1_060, 0)] {
        step(&mut menu, &lying(ms, left));
    }
    assert!(
        !menu.vr_desktop_open,
        "a Menu tap on an open screen closes it"
    );
    let upright = |ms: u64, left: u16| {
        let mut frame = input(ms, 0, 0.0);
        frame.inputs[LEFT] = lying(ms, left).inputs[LEFT];
        frame
    };
    for (ms, left) in [(2_000, MENU), (2_060, 0)] {
        step(&mut menu, &upright(ms, left));
    }
    assert!(menu.vr_desktop_open);
    assert!(
        menu.vr_desktop_pose.position[2] < -1.0,
        "back in front of the eyes"
    );
}

#[test]
fn standalone_desktop_recentres_where_the_user_looks() {
    let menu = overlay(3.0);
    let layout = snail_openxr_client::DesktopLayout {
        curved: false,
        ..snail_openxr_client::DesktopLayout::default()
    };
    let head = lying_on_the_back(input(0, 0, 0.0)).head.unwrap();
    let anchor = menu.desktop_anchor(head);
    assert_eq!(anchor.position, head.position);
    // The cylinder (default) is centred on the anchor and faces along its -Z.
    assert!(near(
        geometry::rotate(anchor.orientation, [0.0, 0.0, -1.0]),
        geometry::UP
    ));
    let shape = snail_openxr_client::desktop_shape(anchor, layout, [1920, 1080]);
    let snail_openxr_client::DesktopShape::Quad { pose, .. } = shape else {
        panic!("flat by default: {shape:?}");
    };
    assert!(
        near(pose.position, [0.0, 0.5 + layout.distance_m, 0.0]),
        "{pose:?}"
    );
    assert!(near(
        geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]),
        [0.0, -1.0, 0.0]
    ));

    // Default curved layout (cylinder) also lands overhead and hits cleanly along +Y.
    let curved_layout = snail_openxr_client::DesktopLayout::default();
    let curved_shape = snail_openxr_client::desktop_shape(anchor, curved_layout, [1920, 1080]);
    let hit = geometry::ray_hit_desktop([0.0, 0.5, 0.0], geometry::UP, curved_shape)
        .expect("upward ray hits ceiling cylinder");
    assert!(
        (hit.uv[0] - 0.5).abs() < 1e-3 && (hit.uv[1] - 0.5).abs() < 1e-3,
        "{:?}",
        hit.uv
    );
    assert!(
        near(hit.point, [0.0, 0.5 + curved_layout.distance_m, 0.0]),
        "{:?}",
        hit.point
    );
    let (kbd_pose, _) = geometry::keyboard_below_desktop(curved_shape, keyboard::KEYBOARD_ASPECT);
    assert!(kbd_pose.position[2] > 0.0);
    assert!(geometry::rotate(kbd_pose.orientation, [0.0, 0.0, 1.0])[1] < -0.5);

    // Upright, the anchor is the head's heading, as before.
    let head = input(0, 0, 0.0).head.unwrap();
    let anchor = menu.desktop_anchor(head);
    let before = snail_openxr_client::desktop_anchor(head);
    assert_eq!(anchor.position, before.position);
    for axis in [[1.0, 0.0, 0.0], geometry::UP, [0.0, 0.0, 1.0]] {
        assert!(near(
            geometry::rotate(anchor.orientation, axis),
            geometry::rotate(before.orientation, axis)
        ));
    }
}

#[test]
fn brightness_dims_content_keyboard_and_toolbar_but_never_the_menu() {
    let mut menu = overlay(3.0);
    let output = step(&mut menu, &input(0, 0, 0.0));
    assert_eq!(output.brightness.dimmed(), None, "100 % by default");

    let half = crate::settings::Brightness::from_percent(50.0).unwrap();
    menu.brightness = half;
    let pose = RigidPose::IDENTITY;
    let uniforms = snail_ui::GooScene::new(
        snail_ui::GooField::new(10.0),
        snail_ui::Appearance::Nacar.liquid(),
    )
    .uniforms();
    let mut output = OverlayFrameOutput {
        quads: [
            PANEL,
            BEAM,
            CURSOR,
            KEYBOARD,
            KEYBOARD_BUBBLE,
            TOOLBAR,
            BEAM_2,
            CURSOR_2,
        ]
        .map(|layer| OverlayQuad::new(layer, pose, [1.0, 1.0]))
        .to_vec(),
        goo: [GOO_MENU, GOO_TOOLBAR, GOO_WATCH]
            .map(|layer| GooQuad {
                layer,
                pose,
                size: [1.0, 1.0],
                uniforms,
                brightness: 1.0,
            })
            .to_vec(),
        ..OverlayFrameOutput::default()
    };
    menu.apply_brightness(0.0, &mut output);
    assert_eq!(output.brightness.scale(), half.color_scale());
    for quad in &output.quads {
        let expected = if matches!(quad.layer, KEYBOARD | KEYBOARD_BUBBLE | TOOLBAR) {
            half.color_scale()
        } else {
            1.0
        };
        assert_eq!(quad.brightness, expected, "layer {}", quad.layer);
    }
    for quad in &output.goo {
        let expected = if quad.layer == GOO_TOOLBAR {
            half.color_scale()
        } else {
            1.0
        };
        assert_eq!(quad.brightness, expected, "goo layer {}", quad.layer);
    }
}

#[test]
fn holding_the_right_stick_opens_after_the_threshold_and_blocks_input() {
    let mut menu = overlay(1.0);
    // The click never reaches the PC while the overlay owns it, and a
    // press longer than a tap but shorter than the hold opens nothing.
    let mut ms = 0;
    while ms <= 800 {
        let output = step(&mut menu, &input(ms, B, 0.0));
        assert_eq!(output.forwarded_inputs[1].unwrap().buttons_pressed, 0);
        ms += 10;
    }
    step(&mut menu, &input(ms, 0, 0.0));
    assert!(!menu.open && !menu.desktop_mode);

    let start = ms + 100;
    let mut opened_at = None;
    for t in (start..start + 1_200).step_by(10) {
        let output = step(&mut menu, &input(t, B, 0.0));
        if menu.open && opened_at.is_none() {
            opened_at = Some(t - start);
            assert_eq!(
                output.forwarded_inputs[1],
                Some(ControllerInputSnapshot::ZERO)
            );
            assert_eq!(output.haptics.len(), 1);
            assert_eq!(layers(&output)[0], PANEL);
        }
    }
    assert_eq!(opened_at, Some(1_000));
    // Still holding after opening: neither closes nor leaks the click.
    let output = step(&mut menu, &input(start + 1_300, B, 0.0));
    assert!(menu.open);
    assert_eq!(
        output.forwarded_inputs[1],
        Some(ControllerInputSnapshot::ZERO)
    );
    // Releasing that click does not close it (it fired, it was not a tap),
    // nor does it switch desktop mode.
    step(&mut menu, &input(start + 1_400, 0, 0.0));
    assert!(menu.open && !menu.desktop_mode);
}

#[test]
fn the_grip_carries_the_menu_softly_and_it_settles_after_release() {
    let mut menu = overlay(1.0);
    for t in (0..=1_200).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    assert!(menu.open && menu.arpa.is_some());
    step(&mut menu, &input(1_300, 0, 0.0));
    let open = menu.panel_pose;

    // Low on the main window, from panel pixels to the world.
    let window = arpa::vision_draw::MAIN_WINDOW_RECT;
    let (width, height) = arpa::PANEL_PX;
    let local = [
        ((window.x + window.w * 0.5) / width as f32 - 0.5) * arpa::stage::PANEL_M[0],
        (0.5 - (window.bottom() - 40.0) / height as f32) * arpa::stage::PANEL_M[1],
    ];
    let point = geometry::add(
        open.position,
        geometry::rotate(open.orientation, [local[0], local[1], 0.0]),
    );
    let aim = aim_at_point(open, point, 0.8);
    let frame = |ms, aim, grip, trigger| {
        let mut frame = input(ms, 0, trigger);
        frame.aim = [None, Some(aim)];
        if let Some(right) = &mut frame.inputs[1] {
            right.grip = grip;
        }
        frame
    };
    // A fist closed away from the menu and swept onto it does not take it.
    let away = RigidPose {
        orientation: [0.0, 1.0, 0.0, 0.0],
        ..aim
    };
    step(&mut menu, &frame(1_393, away, 1.0, 0.0));
    step(&mut menu, &frame(1_396, aim, 1.0, 0.0));
    assert!(menu.panel_grab.is_none());
    step(&mut menu, &frame(1_398, aim, 0.0, 0.0));
    // The trigger alone does not take it.
    step(&mut menu, &frame(1_400, aim, 0.0, 0.0));
    step(&mut menu, &frame(1_407, aim, 0.0, 1.0));
    assert!(menu.panel_grab.is_none());
    step(&mut menu, &frame(1_410, aim, 0.0, 0.0));
    step(&mut menu, &frame(1_414, aim, 1.0, 0.0));
    assert!(menu.panel_grab.is_some());
    step(&mut menu, &frame(1_428, aim, 1.0, 0.0));
    let still = geometry::sub(menu.panel_pose.position, open.position);
    assert!(geometry::length(still) < 1e-3, "no jump: {still:?}");

    let mut moved = aim;
    moved.position[0] += 0.4;
    step(&mut menu, &frame(1_442, moved, 1.0, 0.0));
    let first = menu.panel_pose.position[0] - open.position[0];
    assert!(first > 0.01 && first < 0.2, "it eases: {first}");

    // Released early, it still gets where the hand left it.
    step(&mut menu, &frame(1_456, moved, 0.0, 0.0));
    assert!(menu.panel_grab.is_none());
    let target = menu.panel_settle.expect("still settling");
    for ms in (1_470..3_000).step_by(14) {
        step(&mut menu, &frame(ms, moved, 0.0, 0.0));
    }
    assert!(menu.panel_settle.is_none());
    assert_eq!(menu.panel_pose.position, target.position);
}

#[test]
fn open_menu_shows_laser_and_cursor_and_a_tap_closes() {
    let mut menu = overlay(2.0);
    for t in (0..=2_000).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    assert!(menu.open);
    step(&mut menu, &input(2_100, 0, 0.0));
    let output = step(&mut menu, &input(2_110, 0, 0.0));
    // The right controller points straight ahead at the panel.
    assert_eq!(layers(&output), [PANEL, BEAM, CURSOR]);
    let cursor = output.quads[2];
    assert!(cursor.pose.position[2] < -1.0);

    // A tap closes: laser/cursor disappear at once, fade settles cleanly, nothing leaks afterwards.
    step(&mut menu, &input(2_200, B, 0.0));
    assert!(menu.open);
    let closing = step(&mut menu, &input(2_300, 0, 0.0));
    assert!(!menu.open);
    assert!(!layers(&closing).contains(&BEAM) && !layers(&closing).contains(&CURSOR));
    let settled = step(&mut menu, &input(2_600, 0, 0.7));
    assert!(settled.quads.is_empty());
    assert_eq!(settled.forwarded_inputs[1].unwrap().trigger, 0.7);
}

/// One click of the right stick lasting `ms` from `at`.
fn click_stick(menu: &mut MenuOverlay, at: u64, ms: u64) -> OverlayFrameOutput {
    for t in (at..at + ms).step_by(10) {
        step(menu, &input(t, B, 0.0));
    }
    step(menu, &input(at + ms, 0, 0.0))
}

#[test]
fn tapping_the_right_stick_toggles_desktop_mode() {
    let mut menu = overlay(1.0);
    step(&mut menu, &input(0, 0, 0.0));
    assert!(!menu.desktop_mode && !menu.vr_desktop_open);

    // A tap well under 250 ms: the screen opens with the keyboard.
    let out = click_stick(&mut menu, 100, 120);
    assert!(menu.desktop_mode && menu.vr_desktop_open && !menu.open);
    assert!(!out.haptics.is_empty());
    // Another tap leaves it and puts the screen back as it was (closed);
    // its click never reached the PC.
    let held = step(&mut menu, &input(1_000, B, 0.0));
    assert_eq!(held.forwarded_inputs[1].unwrap().buttons_pressed, 0);
    step(&mut menu, &input(1_100, 0, 0.0));
    assert!(!menu.desktop_mode && !menu.vr_desktop_open);
}

#[test]
fn desktop_mode_keeps_a_screen_that_was_already_open() {
    let mut menu = overlay(1.0);
    let mut out = OverlayFrameOutput::default();
    menu.open_vr_desktop(&input(0, 0, 0.0), &mut out);
    click_stick(&mut menu, 100, 100);
    assert!(menu.desktop_mode && menu.vr_desktop_open);
    click_stick(&mut menu, 600, 100);
    assert!(!menu.desktop_mode);
    assert!(menu.vr_desktop_open, "it was open before the mode");
}

#[test]
fn closing_the_screen_leaves_desktop_mode() {
    let mut menu = overlay(1.0);
    click_stick(&mut menu, 0, 100);
    assert!(menu.desktop_mode);
    let mut out = OverlayFrameOutput::default();
    menu.close_vr_desktop(&mut out);
    step(&mut menu, &input(500, 0, 0.0));
    assert!(!menu.desktop_mode);
}

#[test]
fn remote_text_input_opens_standalone_keyboard_without_desktop_monitor() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(true);
    desktop.set_text_input_available(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    // Simulate Roblox focusing a TextBox over TEXT_INPUT_V1.
    desktop.set_remote_text_input(crate::desktop::RemoteTextInputState {
        open: true,
        session_id: 7,
        multiline: false,
        password: false,
        text: "hello".into(),
    });
    let out = step(&mut menu, &input(100, 0, 0.0));
    assert!(menu.standalone_keyboard);
    assert!(!menu.vr_desktop_open);
    assert!(!menu.desktop_mode);
    assert!(out.quads.iter().any(|q| q.layer == KEYBOARD));
    assert!(!out.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE));

    // Closing focus on the PC hides the standalone keyboard cleanly.
    desktop.set_remote_text_input(crate::desktop::RemoteTextInputState {
        open: false,
        session_id: 7,
        multiline: false,
        password: false,
        text: String::new(),
    });
    let out = step(&mut menu, &input(200, 0, 0.0));
    assert!(!menu.standalone_keyboard);
    assert!(!out.quads.iter().any(|q| q.layer == KEYBOARD));
}

#[test]
fn a_hold_opens_the_menu_and_never_toggles_desktop_mode() {
    let mut menu = overlay(1.0);
    for t in (0..1_100).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    step(&mut menu, &input(1_200, 0, 0.0));
    assert!(menu.open && !menu.desktop_mode && !menu.vr_desktop_open);
    // With the menu open a tap closes it, and that tap is not a toggle.
    click_stick(&mut menu, 2_000, 100);
    assert!(!menu.open && !menu.desktop_mode);
}

#[test]
fn a_click_between_a_tap_and_a_hold_does_nothing() {
    let mut menu = overlay(1.0);
    click_stick(&mut menu, 0, 600);
    assert!(!menu.open && !menu.desktop_mode);
}

#[test]
fn b_no_longer_opens_the_menu() {
    let mut menu = overlay(1.0);
    let b = touch_plus_buttons::B as u16;
    for t in (0..1_500).step_by(10) {
        let out = step(&mut menu, &input(t, b, 0.0));
        // B belongs to the game again.
        assert_eq!(out.forwarded_inputs[1].unwrap().buttons_pressed, b);
    }
    step(&mut menu, &input(1_600, 0, 0.0));
    assert!(!menu.open && !menu.desktop_mode);
}

/// `input` with the «Gota» layer and the right laser aimed from 30 cm
/// in front of `point` (straight down -Z).
fn rocio_input(ms: u64, right_buttons: u16, trigger: f32, point: [f32; 3]) -> OverlayFrameInput {
    let mut frame = input(ms, right_buttons, trigger);
    frame.goo_available = true;
    frame.aim[RIGHT] = Some(RigidPose {
        position: [point[0], point[1], point[2] + 0.3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    });
    frame
}

/// World point of a menu-plane point (metres from the lens centre, y down).
fn on_menu(menu: &MenuOverlay, point: Point) -> [f32; 3] {
    let local = [
        point.x - rocio::LAYER_CENTER.x,
        -(point.y - rocio::LAYER_CENTER.y),
    ];
    offset_pose(menu.panel_pose, local[0], -local[1]).position
}

fn overlay_right_watch(hold_seconds: f32) -> MenuOverlay {
    overlay_with(
        hold_seconds,
        QuestSettings {
            watch: crate::settings::WatchSettings {
                hand: crate::settings::WatchHand::Right,
                ..crate::settings::WatchSettings::default()
            },
            ..QuestSettings::default()
        },
    )
}

#[test]
fn watch_shows_on_a_look_and_its_trigger_stays_out_of_the_game() {
    let mut menu = overlay_right_watch(3.0);
    // Right controller forearm held across chest, back of wrist angled toward eyes.
    let position = [0.05, 1.32, -0.25];
    let eye = [0.0, 1.6, 0.0];
    let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
    let x = to_eye;
    let z = [1.0, 0.0, 0.0];
    let y = geometry::normalize(geometry::cross(z, x)).unwrap();
    let wrist_aim = RigidPose {
        position,
        orientation: geometry::from_axes(x, y, z),
    };
    let placed = menu
        .watch
        .place(
            wrist_aim,
            RigidPose {
                position: eye,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
    // The head looks at the watch.
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let monitor = offset_pose(
        placed.plane,
        watch::MONITOR_CENTER.x,
        watch::MONITOR_CENTER.y,
    )
    .position;
    let normal = geometry::rotate(placed.plane.orientation, [0.0, 0.0, 1.0]);
    let frame = |ms: u64, aimed: bool, left_trigger: f32| {
        let mut frame = input(ms, 0, 0.0);
        frame.goo_available = true;
        frame.head = Some(head);
        frame.aim[RIGHT] = Some(wrist_aim);
        frame.aim[LEFT] = aimed.then_some(RigidPose {
            position: geometry::add(monitor, geometry::scale(normal, 0.3)),
            orientation: placed.plane.orientation,
        });
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger: left_trigger,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };

    // Not yet: the watch thread paints the face at startup; wait for first atlas + glance.
    assert!(step(&mut menu, &frame(0, false, 0.0))
        .foreground_goo
        .is_empty());
    // The watch thread paints the face at startup; the layer waits for it.
    let mut ms = 300;
    let started = std::time::Instant::now();
    let output = loop {
        let output = step(&mut menu, &frame(ms, false, 0.0));
        if !output.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break output;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    };
    assert!(!menu.open);
    assert_eq!(output.foreground_goo.len(), 1);
    assert_eq!(output.foreground_goo[0].layer, GOO_WATCH);
    assert_eq!(output.foreground_goo[0].size, watch::WATCH_SIZE_M);

    // Popped in; the left laser arrives with the trigger released.
    ms += 2_000;
    let output = step(&mut menu, &frame(ms, true, 0.0));
    assert!(output.foreground_quads.iter().any(|q| q.layer == BEAM));
    assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
    assert_eq!(output.haptics.len(), 1, "hover tick");
    // Pulling it presses Monitor and the game does not see the pull.
    let output = step(&mut menu, &frame(ms + 10, true, 0.9));
    assert!(output.desktop_recenter, "Monitor recentres the desktop");
    assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.0);
    // Leaving with the trigger held keeps it masked until released.
    let output = step(&mut menu, &frame(ms + 20, false, 0.9));
    assert!(!output.desktop_recenter);
    assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.0);
    step(&mut menu, &frame(ms + 30, false, 0.0));
    let output = step(&mut menu, &frame(ms + 40, false, 0.8));
    assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.8);

    // A trigger already held when the laser arrives is the game's.
    let output = step(&mut menu, &frame(ms + 50, true, 0.8));
    assert!(!output.desktop_recenter);
    assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.8);
    assert!(!output.foreground_quads.iter().any(|q| q.layer == BEAM));
}

/// Bare hands: the watch sits on the real right wrist and the left index
/// finger presses it by touching it, with no laser and no pinch.
#[test]
fn a_bare_finger_presses_the_watch_on_a_bare_wrist() {
    let mut menu = overlay_right_watch(3.0);
    let eye = [0.0, 1.6, 0.0];
    // Right forearm across the chest, back of the hand turned to the eyes.
    let wrist_position = [0.05, 1.32, -0.25];
    let to_eye = geometry::normalize(geometry::sub(eye, wrist_position)).unwrap();
    let across = [1.0, 0.0, 0.0];
    let z = geometry::normalize(geometry::sub(
        across,
        geometry::scale(to_eye, geometry::dot(across, to_eye)),
    ))
    .unwrap();
    let wrist = RigidPose {
        position: wrist_position,
        orientation: geometry::from_axes(geometry::cross(to_eye, z), to_eye, z),
    };
    let placed = menu
        .watch
        .place(menu.watch.anchor_from_wrist(wrist), RigidPose::IDENTITY)
        .unwrap();
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let monitor = offset_pose(
        placed.plane,
        watch::MONITOR_CENTER.x,
        watch::MONITOR_CENTER.y,
    )
    .position;
    let normal = geometry::rotate(placed.plane.orientation, [0.0, 0.0, 1.0]);
    let tracked = snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID;
    // The left index tip `depth` in front of `point` (`None`: far away).
    let frame_at = |ms: u64, point: [f32; 3], depth: Option<f32>| {
        let mut frame = input(ms, 0, 0.0);
        frame.goo_available = true;
        frame.head = Some(head);
        // Bare hands bring no controller aim of their own here.
        frame.aim = [None; 2];
        frame.inputs = [Some(ControllerInputSnapshot::ZERO); 2];
        frame.optical_hands[RIGHT] = Some(snail_core::HandTrackingHand {
            flags: tracked,
            wrist_position: wrist.position,
            wrist_orientation: wrist.orientation,
            ..snail_core::HandTrackingHand::default()
        });
        let tip = depth.map_or([-0.4, 1.0, -0.2], |depth| {
            geometry::add(point, geometry::scale(normal, depth))
        });
        let left_wrist = [-0.2, 1.2, -0.2];
        let mut left = snail_core::HandTrackingHand {
            flags: tracked,
            wrist_position: left_wrist,
            valid_joint_mask: 1 << 10,
            ..snail_core::HandTrackingHand::default()
        };
        left.joints[10] = snail_core::CompactHandJoint::encode(
            geometry::sub(tip, left_wrist),
            [0.0, 0.0, 0.0, 1.0],
        )
        .unwrap();
        frame.optical_hands[LEFT] = Some(left);
        frame
    };
    let frame = |ms: u64, depth: Option<f32>| frame_at(ms, monitor, depth);

    let mut ms = 0;
    let started = std::time::Instant::now();
    loop {
        let output = step(&mut menu, &frame(ms, None));
        if !output.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    ms += 2_000;
    let output = step(&mut menu, &frame(ms, None));
    assert_eq!(output.foreground_goo.len(), 1, "the glance shows the watch");

    // Coming close hovers: a cursor under the finger, no beam, no press.
    let output = step(&mut menu, &frame(ms + 10, Some(0.03)));
    assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
    assert!(!output.foreground_quads.iter().any(|q| q.layer == BEAM));
    assert!(!output.desktop_recenter);
    // Touching it presses Monitor.
    let output = step(&mut menu, &frame(ms + 20, Some(0.002)));
    assert!(output.desktop_recenter, "the touch pressed Monitor");
    // Holding the finger there does not press again; lifting and touching does.
    let output = step(&mut menu, &frame(ms + 30, Some(-0.005)));
    assert!(!output.desktop_recenter);
    step(&mut menu, &frame(ms + 40, Some(0.03)));
    step(&mut menu, &frame(ms + 50, None));
    // A finger arriving through the wrist (from behind) presses nothing.
    step(&mut menu, &frame(ms + 60, Some(-0.01)));
    let output = step(&mut menu, &frame(ms + 70, Some(0.002)));
    assert!(!output.desktop_recenter);

    // Touching the face opens the menu, which leaves the wrist and
    // floats about 0.7 m away, by the right arm.
    step(&mut menu, &frame(ms + 80, None));
    step(
        &mut menu,
        &frame_at(ms + 90, placed.plane.position, Some(0.03)),
    );
    step(
        &mut menu,
        &frame_at(ms + 100, placed.plane.position, Some(0.002)),
    );
    assert!(menu.watch.is_expanded(), "the touch opened the menu");
    let mut ms = ms + 110;
    let mut output = step(&mut menu, &frame(ms, None));
    assert!(menu.watch.is_afloat());
    for _ in 0..300 {
        ms += 10;
        output = step(&mut menu, &frame(ms, None));
    }
    let floating = output.foreground_goo[0].pose;
    let away = geometry::length(geometry::sub(floating.position, eye));
    assert!((0.5..=0.7).contains(&away), "{away} m from the eyes");
    assert!(floating.position[0] > eye[0] + 0.1, "by the right arm");
    // Out of reach of the finger, the left hand's ray and pinch work it.
    let ray_from = [-0.2, 1.25, -0.25];
    let to_menu = geometry::normalize(geometry::sub(floating.position, ray_from)).unwrap();
    let ray = |ms: u64, pinch: f32| {
        let mut frame = frame(ms, None);
        frame.aim[LEFT] = Some(RigidPose {
            position: ray_from,
            orientation: geometry::billboard(ray_from, geometry::sub(ray_from, to_menu))
                .unwrap()
                .orientation,
        });
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger: pinch,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    let output = step(&mut menu, &ray(ms + 10, 0.0));
    assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
    assert!(output.foreground_quads.iter().any(|q| q.layer == BEAM));
    let output = step(&mut menu, &ray(ms + 20, 1.0));
    assert_eq!(
        output.forwarded_inputs[LEFT].map(|input| input.trigger),
        Some(0.0),
        "the pinch stays out of the game"
    );
    // The watch's own hand works it just as well, by its ray and pinch.
    let ray_from = [0.25, 1.25, -0.25];
    let to_menu = geometry::normalize(geometry::sub(floating.position, ray_from)).unwrap();
    let right_ray = |ms: u64, pinch: f32| {
        let mut frame = frame(ms, None);
        frame.aim[RIGHT] = Some(RigidPose {
            position: ray_from,
            orientation: geometry::billboard(ray_from, geometry::sub(ray_from, to_menu))
                .unwrap()
                .orientation,
        });
        frame.inputs[RIGHT] = Some(ControllerInputSnapshot {
            trigger: pinch,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    step(&mut menu, &ray(ms + 30, 0.0));
    let output = step(&mut menu, &right_ray(ms + 40, 0.0));
    assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
    let output = step(&mut menu, &right_ray(ms + 50, 1.0));
    assert_eq!(
        output.forwarded_inputs[RIGHT].map(|input| input.trigger),
        Some(0.0),
        "the watch hand's pinch stays out of the game too"
    );
}

/// A PC with clips on: the bubble pops in with the menu, a tap unfolds
/// it and «Save clip» asks the PC for a clip.
#[test]
fn streamers_bubble_unfolds_and_saves_a_clip() {
    use snail_protocol::{
        ClipResult, Message, Sequence, SettingApply, SettingDescriptor, SettingId, SettingRange,
        SettingValue, SettingsSnapshot, StreamersFlags, StreamersStatus, WireList,
    };
    let remote = crate::remote_settings::RemoteSettingsHandle::default();
    remote.begin_session(true);
    remote.begin_streamers(true);
    let setting = |id, value, range| SettingDescriptor {
        id,
        value,
        range,
        apply: SettingApply::Live,
    };
    let options = |options| SettingRange::Enum { options };
    let settings = [
        setting(
            SettingId::CLIPS_ENABLED,
            SettingValue::Bool(true),
            SettingRange::Bool,
        ),
        setting(SettingId::CLIP_SECONDS, SettingValue::Enum(3), options(11)),
        setting(SettingId::CLIP_QUALITY, SettingValue::Enum(1), options(3)),
        setting(
            SettingId::CLIP_MIC,
            SettingValue::Bool(false),
            SettingRange::Bool,
        ),
        setting(
            SettingId::MIRROR_ENABLED,
            SettingValue::Bool(false),
            SettingRange::Bool,
        ),
        setting(
            SettingId::SPECTATOR_RESOLUTION,
            SettingValue::Enum(1),
            options(3),
        ),
        setting(SettingId::SPECTATOR_VIEW, SettingValue::Enum(0), options(2)),
        setting(SettingId::CLIP_CODEC, SettingValue::Enum(0), options(3)),
    ];
    assert!(remote.receive(&Message::SettingsSnapshot(SettingsSnapshot {
        sequence: Sequence::new(1),
        revision: 1,
        settings: WireList::new(&settings),
    })));
    assert!(remote.receive(&Message::StreamersStatus(StreamersStatus {
        sequence: Sequence::new(0),
        result: ClipResult::Report,
        flags: StreamersFlags::RECORDING,
        codecs: 1,
        buffered_ms: 30_000,
        ram_kib: 80_000,
        last_clip_ms: 0,
        mirror_fps_x10: 0,
        saved_clips: 0,
    })));
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings {
            menu_hold: MenuHold::from_seconds(2.0).unwrap(),
            ..QuestSettings::with_rocio()
        },
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: remote.clone(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let away = [5.0, 5.0, 5.0];
    for t in (0..=2_000).step_by(10) {
        step(&mut menu, &rocio_input(t, B, 0.0, away));
    }
    assert!(menu.open);
    let mut ms = 2_100;
    let started = std::time::Instant::now();
    loop {
        let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        if output.goo.iter().any(|goo| goo.layer == GOO_SIDE) {
            break;
        }
        assert!(started.elapsed().as_secs() < 5, "the bubble never showed");
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    // Settle, point at the folded drop and pull: it unfolds.
    for _ in 0..200 {
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    }
    let drop = on_menu(&menu, Side::Streamers.bubble_center());
    ms += 10;
    let hovering = step(&mut menu, &rocio_input(ms, 0, 0.0, drop));
    assert!(
        layers(&hovering).contains(&CURSOR),
        "the laser is on the bubble"
    );
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 1.0, drop));
    assert!(menu.streamers.bubble.animating(ms as f64 * 1e-3));
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, drop));
    for _ in 0..200 {
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    }
    // The panel covers the lens: no Rocío lens screen or drops meanwhile.
    ms += 10;
    let open = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    assert!(open.goo.iter().any(|goo| goo.layer == GOO_SIDE));
    assert!(!open.goo.iter().any(|goo| goo.layer == GOO_MENU));
    assert!(!layers(&open).contains(&PANEL));
    // «Save clip» (panel picture 192, 240).
    let save = on_menu(
        &menu,
        SideBubbles::panel_point(Side::Streamers, Point::new(192.0, 240.0)),
    );
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, save));
    assert_eq!(menu.streamers.hover, Some(Control::Save));
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 1.0, save));
    assert!(
        remote.snapshot().streamers.save.is_some(),
        "a save was queued"
    );
    assert_eq!(menu.streamers.save, SaveView::Saving);

    // Deliver Saved status, release trigger, and verify toast expires after 6s.
    assert_eq!(
        remote.take_outgoing(Sequence::new(1)),
        Some(crate::remote_settings::Outgoing::Query)
    );
    let save_seq = Sequence::new(42);
    assert!(remote.take_outgoing(save_seq).is_some());
    assert!(remote.receive(&Message::StreamersStatus(StreamersStatus {
        sequence: save_seq,
        result: ClipResult::Saved,
        flags: StreamersFlags::RECORDING,
        codecs: 1,
        buffered_ms: 30_000,
        ram_kib: 80_000,
        last_clip_ms: 30_000,
        mirror_fps_x10: 0,
        saved_clips: 1,
    })));
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, save));
    assert_eq!(menu.streamers.save, SaveView::Saved(30));
    ms += 6_100;
    step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    assert_eq!(menu.streamers.save, SaveView::Idle);

    // Dragging the slider off-panel still commits CLIP_SECONDS on trigger release.
    let slider_start = on_menu(
        &menu,
        SideBubbles::panel_point(Side::Streamers, Point::new(50.0, 190.0)),
    );
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, slider_start));
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 1.0, slider_start));
    assert!(menu.streamers.dragging.is_some());
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 1.0, away));
    assert!(menu.streamers.dragging.is_some());
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    assert!(menu.streamers.dragging.is_none());
    assert!(remote.snapshot().pending.is_some());

    // Session restart resets local/save state cleanly.
    remote.end_session();
    remote.begin_session(false);
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    assert!(!menu.streamers.available);
    assert!(menu.streamers.local.is_none());
    assert_eq!(menu.streamers.save, SaveView::Idle);
}

#[test]
fn tracking_drop_opens_over_the_lens_and_picks_a_source() {
    use snail_protocol::{
        Message, Sequence, SettingApply, SettingDescriptor, SettingId, SettingRange, SettingValue,
        SettingsSnapshot, WireList,
    };
    let remote = crate::remote_settings::RemoteSettingsHandle::default();
    remote.begin_session(true);
    remote.begin_body_session(true);
    remote.begin_tracking(true);
    let settings = [
        SettingDescriptor {
            id: SettingId::BODY_SOURCE,
            value: SettingValue::Enum(0),
            range: SettingRange::Enum { options: 3 },
            apply: SettingApply::Live,
        },
        SettingDescriptor {
            id: SettingId::BODY_AUTO_REAL,
            value: SettingValue::Bool(true),
            range: SettingRange::Bool,
            apply: SettingApply::Live,
        },
    ];
    assert!(remote.receive(&Message::SettingsSnapshot(SettingsSnapshot {
        sequence: Sequence::new(1),
        revision: 1,
        settings: WireList::new(&settings),
    })));
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings {
            menu_hold: MenuHold::from_seconds(2.0).unwrap(),
            ..QuestSettings::with_rocio()
        },
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: remote.clone(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let away = [5.0, 5.0, 5.0];
    for t in (0..=2_000).step_by(10) {
        step(&mut menu, &rocio_input(t, B, 0.0, away));
    }
    assert!(menu.open);
    let mut ms = 2_100;
    let started = std::time::Instant::now();
    loop {
        let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        if output.goo.iter().any(|goo| goo.layer == GOO_SIDE) {
            break;
        }
        assert!(started.elapsed().as_secs() < 5, "the drop never showed");
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    assert!(!menu.streamers.bubble.available(Side::Streamers));
    assert!(menu.streamers.bubble.available(Side::Tracking));
    for _ in 0..200 {
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    }
    let drop = on_menu(&menu, Side::Tracking.bubble_center());
    for (trigger, point) in [(0.0, drop), (1.0, drop), (0.0, drop)] {
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, trigger, point));
    }
    for _ in 0..200 {
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    }
    assert_eq!(menu.streamers.bubble.active(), Some(Side::Tracking));
    ms += 10;
    let open = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    assert!(
        !open.goo.iter().any(|goo| goo.layer == GOO_MENU),
        "lens hidden"
    );

    // «Estimated» chip.
    let content = menu
        .streamers
        .tracking
        .content(snail_ui::Language::English, 0.0)
        .unwrap();
    let chip =
        tracking_face::control_rect(&content, tracking_face::TrackingControl::Source(1)).unwrap();
    let px = Point::new(chip.x + chip.w * 0.5, chip.y + chip.h * 0.5);
    let point = on_menu(&menu, SideBubbles::panel_point(Side::Tracking, px));
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 0.0, point));
    assert_eq!(
        menu.streamers.tracking.hover,
        Some(tracking_face::TrackingControl::Source(1))
    );
    ms += 10;
    step(&mut menu, &rocio_input(ms, 0, 1.0, point));
    let pending = remote.snapshot().pending.expect("an update was queued");
    assert!(pending
        .changes
        .iter()
        .any(|c| c.id == SettingId::BODY_SOURCE && c.value == SettingValue::Enum(1)));
}

#[test]
fn rocio_menu_swaps_the_chosen_drop_into_the_lens() {
    let mut menu = overlay_with(2.0, QuestSettings::with_rocio());
    let away = [5.0, 5.0, 5.0];
    for t in (0..=2_000).step_by(10) {
        step(&mut menu, &rocio_input(t, B, 0.0, away));
    }
    assert!(menu.open);
    // The menu thread paints the atlas at startup; the liquid waits for it.
    let mut ms = 2_100;
    let started = std::time::Instant::now();
    let output = loop {
        let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        if !output.goo.is_empty() || started.elapsed().as_secs() > 5 {
            break output;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    };
    assert_eq!(output.goo.len(), 1);
    assert_eq!(output.goo[0].layer, GOO_MENU);
    assert_eq!(output.goo[0].pose, menu.panel_pose);
    let panel = output
        .quads
        .iter()
        .find(|quad| quad.layer == PANEL)
        .unwrap();
    let shift = geometry::sub(panel.pose.position, menu.panel_pose.position);
    assert!(
        (shift[0] + rocio::LAYER_CENTER.x).abs() < 1e-4,
        "lens right of the drops"
    );

    // Let the opening pop settle, then point at Audio and pull.
    ms += 2_000;
    step(&mut menu, &rocio_input(ms, 0, 0.0, away));
    let now = ms as f64 * 1e-3;
    let audio = on_menu(&menu, menu.rocio.motion(Bubble::Audio, now).center);
    ms += 10;
    let hovering = step(&mut menu, &rocio_input(ms, 0, 0.0, audio));
    assert_eq!(menu.rocio.hovered(), Some(Bubble::Audio));
    assert_eq!(
        layers(&hovering),
        [PANEL, BEAM, CURSOR],
        "PANEL must compose before BEAM and CURSOR so the laser dot stays visible"
    );
    // Trigger hysteresis survives across open-menu frames (pointer is not reset every frame).
    ms += 10;
    let choose_out = step(&mut menu, &rocio_input(ms, 0, 1.0, audio));
    assert_eq!(menu.rocio.active(), Bubble::Audio);
    ms += 10;
    let hold_out = step(&mut menu, &rocio_input(ms, 0, 0.5, away));
    assert!(
        menu.rocio_primary,
        "trigger at 0.5 (> 0.4 release) stays held"
    );

    let mut haptics = choose_out.haptics.len() + hold_out.haptics.len();
    let mut hidden = false;
    for _ in 0..150 {
        ms += 10;
        let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        haptics += output.haptics.len();
        hidden |= !output.quads.iter().any(|quad| quad.layer == PANEL);
    }
    assert_eq!(haptics, 2, "anticipation and landing");
    assert!(hidden, "the lens screen hides while it changes");
    assert_eq!(menu.shown_bubble, Some(Bubble::Audio));
    assert!(menu.open, "choosing a drop does not close the menu");
}

/// Steps with the same input until the menu thread has answered.
fn step_until(
    menu: &mut MenuOverlay,
    ms: &mut u64,
    frame: impl Fn(u64) -> OverlayFrameInput,
    done: impl Fn(&MenuOverlay, &OverlayFrameOutput) -> bool,
) -> OverlayFrameOutput {
    for _ in 0..3_000 {
        *ms += 10;
        let output = step(menu, &frame(*ms));
        if done(menu, &output) {
            return output;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the menu thread never answered");
}

#[test]
fn arpa_lays_its_strokes_behind_the_panel_with_the_laser_on_top() {
    let mut menu = overlay(3.0);
    menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
    let mut ms = 1_000;
    let output = step_until(
        &mut menu,
        &mut ms,
        |ms| input(ms, 0, 0.0),
        |menu, output| {
            menu.renderer.panel_image().is_some()
                && if arpa::vision_draw::ENABLED {
                    layers(output).contains(&PANEL)
                } else {
                    layers(output).contains(&(STROKES + 2))
                }
        },
    );
    if arpa::vision_draw::ENABLED {
        assert_eq!(layers(&output), [PANEL, BEAM, CURSOR]);
    } else {
        assert_eq!(
            layers(&output),
            [STROKES, STROKES + 1, STROKES + 2, PANEL, BEAM, CURSOR]
        );
        let distance = |quad: &OverlayQuad| -quad.pose.position[2];
        for pair in output.quads[..4].windows(2) {
            assert!(distance(&pair[0]) > distance(&pair[1]) + 0.02);
        }
    }
    assert!(output.goo.is_empty(), "no liquid layer of its own");
    // Every picture has the size its layer was made with.
    let specs = menu.layer_specs();
    let check_layers: &[usize] = if arpa::vision_draw::ENABLED {
        &[PANEL]
    } else {
        &[PANEL, STROKES, STROKES + 1, STROKES + 2]
    };
    for &layer in check_layers {
        let image = menu.latest_image(layer, 0).unwrap();
        assert!(image.matches(specs[layer]), "{layer}");
        assert!(menu.latest_image(layer, image.revision).is_none());
    }
}

#[test]
fn arpa_ignores_drifting_sticks_and_uses_their_click() {
    let mut menu = overlay(3.0);
    menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
    let frame = |ms: u64, left: u64, axis: f32| {
        let mut frame = input(ms, 0, 0.0);
        for hand in [LEFT, RIGHT] {
            frame.inputs[hand] = Some(ControllerInputSnapshot {
                thumbstick: [axis, axis],
                buttons_pressed: if hand == LEFT { left as u16 } else { 0 },
                ..ControllerInputSnapshot::ZERO
            });
        }
        frame
    };
    let mut ms = 1_000;
    step_until(
        &mut menu,
        &mut ms,
        |ms| frame(ms, 0, 0.0),
        |menu, _| menu.renderer.panel_image().is_some(),
    );
    for axis in [0.3, 1.0, -1.0, 0.9] {
        ms += 10;
        let output = step(&mut menu, &frame(ms, 0, axis));
        assert_eq!(menu.last_pointer.unwrap().scroll, 0.0);
        assert!(output.haptics.is_empty(), "{axis}");
        // The game sees no stick either.
        let forwarded = output.forwarded_inputs[LEFT].unwrap();
        assert_eq!(forwarded.thumbstick, [0.0, 0.0]);
    }
    assert_eq!(menu.appearance, Appearance::Nacar);
    // Under the visionOS redesign, clicking the left stick does not cycle
    // color themes or show the phantom Undo Color toast.
    let click = touch_plus_buttons::THUMBSTICK_CLICK;
    for _ in 0..20 {
        ms += 10;
        step(&mut menu, &frame(ms, click, 0.0));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(menu.appearance, Appearance::Nacar);
}

#[test]
fn the_alarm_opens_the_menu_calls_and_closes_it_again() {
    let mut menu = overlay(3.0);
    let b = touch_plus_buttons::B as u16;
    step(&mut menu, &input(1_000, 0, 0.0));
    let mut out = OverlayFrameOutput::default();
    menu.alarm_rings(true, &mut out);
    // Without the focus of the headset it waits, calling all the same.
    let mut away = input(1_010, 0, 0.0);
    away.focused = false;
    assert_eq!(step(&mut menu, &away).haptics.len(), 2);
    assert!(!menu.open);
    // Lying down it comes where the user looks.
    let output = step(&mut menu, &lying_on_the_back(input(1_020, 0, 0.0)));
    assert!(menu.open && layers(&output).contains(&PANEL));
    assert!(menu.panel_pose.position[1] > 1.0, "{:?}", menu.panel_pose);
    let calls = |menu: &mut MenuOverlay, from: u64| {
        (0..30)
            .map(|i| step(menu, &input(from + i * 100, 0, 0.0)).haptics)
            .filter(|haptics| haptics.iter().any(|h| h.amplitude > 0.6))
            .count()
    };
    assert_eq!(calls(&mut menu, 1_100), 2, "every 1.2 s");
    // B does not close a menu that still rings: it turns the alarm off.
    step(&mut menu, &input(4_100, b, 0.0));
    step(&mut menu, &input(4_200, 0, 0.0));
    assert!(menu.open);
    menu.alarm_rings(false, &mut out);
    assert!(!menu.open);
    assert_eq!(calls(&mut menu, 5_000), 0);

    // A menu the user had open stays open.
    menu.open(&input(9_000, 0, 0.0), &mut out);
    menu.alarm_rings(true, &mut out);
    step(&mut menu, &input(9_010, 0, 0.0));
    menu.alarm_rings(false, &mut out);
    assert!(menu.open);
}

#[test]
fn sleep_mode_dims_without_steps_and_gives_the_brightness_back() {
    let mut menu = overlay(3.0);
    menu.brightness = crate::settings::Brightness::from_percent(80.0).unwrap();
    let scale = |menu: &mut MenuOverlay, dt: f32| {
        let mut output = OverlayFrameOutput::default();
        menu.apply_brightness(dt, &mut output);
        output.brightness.scale()
    };
    let own = scale(&mut menu, 0.011);
    assert_eq!(own, menu.brightness.color_scale());
    // One percent per message, as the menu thread sends them.
    let mut last = own;
    for percent in (5..80).rev() {
        menu.sleep_dim.target = Some(percent as f32);
        for _ in 0..20 {
            let next = scale(&mut menu, 0.011);
            assert!(next <= last && last - next < 0.004, "{last} {next}");
            last = next;
        }
    }
    for _ in 0..400 {
        last = scale(&mut menu, 0.011);
    }
    // Below the 20 % of the user's slider.
    let asleep = crate::settings::Brightness::scale_of(5.0);
    assert!((last - asleep).abs() < 1e-5 && last > 0.0);
    menu.sleep_dim.target = None;
    for _ in 0..400 {
        last = scale(&mut menu, 0.011);
    }
    assert_eq!(last, own);
    assert!(menu.sleep_dim.shown.is_none());
}

#[test]
fn arpa_taps_the_hand_that_points() {
    let mut menu = overlay(3.0);
    menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
    let mut ms = 1_000;
    // Pointing at a bubble is felt once, in the hand of the laser.
    let on_audio = |ms: u64| {
        let mut frame = input(ms, 0, 0.0);
        frame.aim[RIGHT] = Some(RigidPose {
            position: [-0.47, 1.537, -0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        });
        frame
    };
    let output = step_until(&mut menu, &mut ms, on_audio, |_, output| {
        !output.haptics.is_empty()
    });
    assert_eq!(output.haptics.len(), 1);
    assert_eq!(output.haptics[0].controller_id, ControllerId::RIGHT);
    assert!(output.haptics[0].amplitude < 0.2);
}

#[test]
fn a_light_appearance_of_before_shows_as_the_closest_one() {
    let menu = overlay_with(
        3.0,
        QuestSettings {
            appearance: Appearance::FrutigerAereo,
            ..QuestSettings::default()
        },
    );
    assert_eq!(menu.appearance, Appearance::Azul);
    let previous = overlay_with(
        3.0,
        QuestSettings {
            appearance: Appearance::FrutigerAereo,
            ..QuestSettings::with_rocio()
        },
    );
    assert_eq!(previous.appearance, Appearance::FrutigerAereo);
}

#[test]
fn without_the_gota_layer_the_menu_is_the_classic_panel() {
    let mut menu = overlay_with(2.0, QuestSettings::with_rocio());
    for t in (0..=2_000).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    let output = step(&mut menu, &input(2_100, 0, 0.0));
    assert!(output.goo.is_empty());
    assert_eq!(output.quads[0].pose, menu.panel_pose);
    assert_eq!(menu.rocio_layout, Some(false));
}

#[test]
fn ring_appears_after_a_tap_of_the_right_stick() {
    let mut menu = overlay(3.0);
    for t in (0..250).step_by(10) {
        assert!(step(&mut menu, &input(t, B, 0.0)).quads.is_empty(), "{t}");
    }
    step(&mut menu, &input(500, B, 0.0));
    // The menu thread paints the ring asynchronously (after its first panel).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while menu.renderer.ring_image().is_none() {
        assert!(std::time::Instant::now() < deadline, "ring never painted");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let output = step(&mut menu, &input(510, B, 0.0));
    assert_eq!(layers(&output), [RING]);
    let ring = output.quads[0];
    assert!((ring.pose.position[1] - (1.3 + RING_LIFT)).abs() < 1e-5);
}

#[test]
fn lost_focus_resets_the_gesture() {
    let mut menu = overlay(2.0);
    for t in (0..1_500).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    let mut unfocused = input(1_500, B, 0.0);
    unfocused.focused = false;
    step(&mut menu, &unfocused);
    for t in (1_510..3_000).step_by(10) {
        step(&mut menu, &input(t, B, 0.0));
    }
    assert!(!menu.open, "the count restarted when focus came back");
    step(&mut menu, &input(3_600, B, 0.0));
    assert!(menu.open);
}

#[test]
fn opens_by_itself_when_asked_and_requests_the_saved_refresh_rate() {
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings {
            refresh_hz: Some(90),
            ..QuestSettings::default()
        },
        settings_dir: None,
        links: None,
        open_at_start: true,
        battery: None,
    })
    .unwrap();
    let mut unfocused = input(0, 0, 0.0);
    unfocused.focused = false;
    let output = step(&mut menu, &unfocused);
    assert!(!menu.open, "waits for focus");
    // The rate is asked for as soon as the runtime lists its rates.
    assert_eq!(output.request_refresh_hz, Some(90.0));
    let output = step(&mut menu, &input(10, 0, 0.0));
    assert!(menu.open);
    assert_eq!(output.request_refresh_hz, None, "asked once");
    // A short B press closes it like any other opening.
    step(&mut menu, &input(30, B, 0.0));
    step(&mut menu, &input(130, 0, 0.0));
    assert!(!menu.open);
}

#[test]
fn a_pairing_request_opens_the_menu_once() {
    use crate::pairing::PairingPhase;

    let pairing = PairingHandle::new(None);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: Some(pairing.clone()),
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    step(&mut menu, &input(0, 0, 0.0));
    assert!(!menu.open, "nothing to pair");

    pairing.publish(PairingPhase::Required(None), false);
    let mut unfocused = input(10, 0, 0.0);
    unfocused.focused = false;
    step(&mut menu, &unfocused);
    assert!(!menu.open, "waits for focus");
    step(&mut menu, &input(20, 0, 0.0));
    assert!(menu.open);

    // Closed by the user: the same request does not open it again, not
    // even when it moves on.
    step(&mut menu, &input(30, B, 0.0));
    step(&mut menu, &input(130, 0, 0.0));
    assert!(!menu.open);
    pairing.publish(PairingPhase::EnterCode(None), false);
    step(&mut menu, &input(140, 0, 0.0));
    assert!(!menu.open);

    // Paired, and later asked again: a new request.
    pairing.publish(PairingPhase::Paired, true);
    step(&mut menu, &input(150, 0, 0.0));
    assert!(!menu.open);
    pairing.publish(PairingPhase::Required(None), true);
    step(&mut menu, &input(160, 0, 0.0));
    assert!(menu.open);
}

#[test]
fn static_layers_upload_once() {
    let mut menu = overlay(3.0);
    let specs = menu.layer_specs();
    assert_eq!(specs.len(), STROKES + 4);
    let previous = overlay_with(3.0, QuestSettings::with_rocio());
    assert_eq!(previous.layer_specs().len(), STROKES + 1);
    assert!(specs.len() <= snail_openxr_client::MAX_OVERLAY_LAYERS);
    for layer in [BEAM, CURSOR, BEAM_2, CURSOR_2] {
        let image = menu.latest_image(layer, 0).unwrap();
        assert!(image.matches(specs[layer]));
        assert!(menu.latest_image(layer, image.revision).is_none());
    }
    assert!(menu.latest_image(specs.len(), 0).is_none());
}

#[test]
fn menu_tap_toggles_vr_desktop_blocks_aiming_hand_and_grabs() {
    const Y: u16 = touch_plus_buttons::Y as u16;
    let mut menu = overlay(3.0);

    let frame_with = |ms: u64,
                      left_btn: u16,
                      right_aim: RigidPose,
                      right_trigger: f32,
                      right_grip: f32|
     -> OverlayFrameInput {
        OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                Some(RigidPose {
                    position: [-0.2, 1.2, -0.3],
                    // Point left hand away (+X) so it does not hit the screen.
                    orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                }),
                Some(right_aim),
            ],
            inputs: [
                Some(ControllerInputSnapshot {
                    buttons_pressed: left_btn,
                    buttons_touched: left_btn,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot {
                    trigger: right_trigger,
                    grip: right_grip,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        }
    };

    let aim_at_screen = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let aim_away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };

    // A left Menu tap opens the in-VR desktop overlay; Y alone does nothing.
    step(&mut menu, &frame_with(0, Y, aim_at_screen, 0.0, 0.0));
    step(&mut menu, &frame_with(60, 0, aim_at_screen, 0.0, 0.0));
    step(&mut menu, &frame_with(160, Y, aim_at_screen, 0.0, 0.0));
    step(&mut menu, &frame_with(220, 0, aim_at_screen, 0.0, 0.0));
    step(&mut menu, &frame_with(260, Y, aim_at_screen, 0.0, 0.0));
    assert!(!menu.vr_desktop_open, "Y no longer opens the monitor");
    step(&mut menu, &frame_with(280, 0, aim_at_screen, 0.0, 0.0));
    let opened = step(
        &mut menu,
        &frame_with(320, MENU | Y, aim_at_screen, 0.8, 0.0),
    );
    assert!(menu.vr_desktop_open);
    // Right hand aims at the screen -> blocked from VRChat, keyboard + laser + cursor shown.
    assert_eq!(
        opened.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO)
    );
    assert_eq!(layers(&opened), [KEYBOARD, TOOLBAR, BEAM, CURSOR]);
    // Left hand aims away -> passes through to VRChat, minus Menu.
    assert_eq!(opened.forwarded_inputs[LEFT].unwrap().buttons_pressed, Y);

    // Aim right hand away -> trigger passes through to VRChat (after release);
    // the anchored keyboard and toolbar quads remain visible.
    step(&mut menu, &frame_with(360, 0, aim_away, 0.0, 0.0));
    let away = step(&mut menu, &frame_with(400, 0, aim_away, 0.9, 0.0));
    assert_eq!(away.forwarded_inputs[RIGHT].unwrap().trigger, 0.9);
    assert_eq!(layers(&away), [KEYBOARD, TOOLBAR]);

    // Grab with right grip while aiming at screen and move it to the right.
    let before_pos = menu.vr_desktop_pose.position;
    let kbd_before = away.quads[0].pose.position;
    let grab_start = step(&mut menu, &frame_with(450, 0, aim_at_screen, 0.0, 0.8));
    assert!(menu.vr_desktop_grab.is_some());
    assert_eq!(
        layers(&grab_start),
        [KEYBOARD, TOOLBAR, BEAM],
        "anchored keyboard renders before grab beam so the laser stays visible on top"
    );
    let moved_aim = RigidPose {
        position: [0.6, 1.5, -0.3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let grabbing = step(&mut menu, &frame_with(480, 0, moved_aim, 0.0, 0.8));
    assert_eq!(
        grabbing.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO)
    );
    assert!(menu.vr_desktop_pose.position[0] > before_pos[0] + 0.3);
    let kbd_after = grabbing
        .quads
        .iter()
        .find(|q| q.layer == KEYBOARD)
        .unwrap()
        .pose
        .position;
    assert!(
        kbd_after[0] > kbd_before[0] + 0.3,
        "anchored keyboard must follow the grabbed screen"
    );
    // Release grip ends grab.
    step(&mut menu, &frame_with(520, 0, moved_aim, 0.0, 0.0));
    assert!(menu.vr_desktop_grab.is_none());

    // Sweeping across the screen while ALREADY holding grip (e.g. VRChat Fist)
    // must NOT start a grab.
    step(&mut menu, &frame_with(540, 0, aim_away, 0.0, 0.9));
    step(&mut menu, &frame_with(560, 0, moved_aim, 0.0, 0.9));
    assert!(
        menu.vr_desktop_grab.is_none(),
        "already-held grip swept onto screen must not yank it"
    );
    step(&mut menu, &frame_with(580, 0, aim_away, 0.0, 0.0));

    // A second Menu tap closes it; the game never sees Menu itself.
    let closing = step(&mut menu, &frame_with(600, MENU, aim_away, 0.0, 0.0));
    assert!(!menu.vr_desktop_open);
    assert_eq!(closing.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
}

#[test]
fn a_bare_hand_carries_the_screen_but_never_resizes_or_pushes_it() {
    let mut menu = overlay(3.0);
    let frame_with = |ms: u64,
                      left_btn: u16,
                      right_aim: RigidPose,
                      right: ControllerInputSnapshot,
                      optical: bool|
     -> OverlayFrameInput {
        let mut frame = OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                Some(RigidPose {
                    position: [-0.2, 1.2, -0.3],
                    orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                }),
                Some(right_aim),
            ],
            inputs: [
                Some(ControllerInputSnapshot {
                    buttons_pressed: left_btn,
                    buttons_touched: left_btn,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(right),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        };
        if optical {
            frame.optical_hands[RIGHT] = Some(snail_core::HandTrackingHand {
                flags: snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID,
                pinch_strength: [0, 0, 0, (right.grip * 255.0) as u8],
                ..snail_core::HandTrackingHand::default()
            });
        }
        frame
    };
    let aim_at_screen = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let moved_aim = RigidPose {
        position: [0.6, 1.5, -0.3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let idle = ControllerInputSnapshot::ZERO;
    // The thumb-to-little-finger pinch arrives as grip (`hands::pinch_input`).
    // A stick never comes from a hand; it is set here to prove it is ignored.
    let pinch = ControllerInputSnapshot {
        grip: 0.9,
        thumbstick: [1.0, 1.0],
        ..ControllerInputSnapshot::ZERO
    };

    step(&mut menu, &frame_with(0, 0, aim_at_screen, idle, true));
    step(&mut menu, &frame_with(40, MENU, aim_at_screen, idle, true));
    step(&mut menu, &frame_with(80, 0, aim_at_screen, idle, true));
    assert!(menu.vr_desktop_open);
    let size = menu.vr_desktop_size;
    let before = menu.vr_desktop_pose.position;

    let grabbing = step(&mut menu, &frame_with(120, 0, aim_at_screen, pinch, true));
    let grab = menu.vr_desktop_grab.expect("the pinch grabs the screen");
    assert!(grab.optical);
    assert_eq!(
        grabbing.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO),
        "the grabbing pinch does not reach the game"
    );
    for ms in (160..=1_000).step_by(40) {
        step(&mut menu, &frame_with(ms, 0, moved_aim, pinch, true));
    }
    assert!(
        menu.vr_desktop_pose.position[0] > before[0] + 0.3,
        "it follows the hand"
    );
    assert_eq!(
        menu.vr_desktop_size, size,
        "a hand never resizes the screen"
    );
    assert_eq!(
        menu.vr_desktop_grab.map(|grab| grab.distance),
        Some(grab.distance),
        "a hand never pushes the screen away or pulls it closer"
    );
    step(&mut menu, &frame_with(1_040, 0, moved_aim, idle, true));
    assert!(
        menu.vr_desktop_grab.is_none(),
        "opening the fingers drops it"
    );

    // The same stick on a controller still resizes and pushes it away.
    let held = ControllerInputSnapshot {
        thumbstick: [0.0; 2],
        ..pinch
    };
    step(&mut menu, &frame_with(1_080, 0, moved_aim, held, false));
    let distance = menu.vr_desktop_grab.expect("controller grab").distance;
    for ms in (1_120..=1_600).step_by(40) {
        step(&mut menu, &frame_with(ms, 0, moved_aim, pinch, false));
    }
    assert!(menu.vr_desktop_size[0] > size[0]);
    assert!(menu.vr_desktop_grab.unwrap().distance > distance);
}

#[test]
fn menu_button_only_reaches_the_game_without_an_overlay() {
    let with_menu = |ms: u64, left: u16| {
        let mut frame = input(ms, 0, 0.0);
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            buttons_pressed: left,
            buttons_touched: left,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    // Overlay supported: Menu toggles the monitor and never reaches VRChat.
    let mut menu = overlay(3.0);
    let out = step(&mut menu, &with_menu(0, MENU));
    assert!(menu.vr_desktop_open);
    assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    // Held: still hidden, and holding does not toggle again.
    let held = step(&mut menu, &with_menu(500, MENU));
    assert!(menu.vr_desktop_open);
    assert_eq!(held.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

    // No overlay on this PC: Menu is just another button for the game.
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(false);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let out = step(&mut menu, &with_menu(0, MENU));
    assert!(!menu.vr_desktop_open);
    assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, MENU);
}

#[test]
fn space_drag_toggle_row_flips_the_local_setting_and_needs_the_capability() {
    let mut ui = StreamersUi::new(None, Appearance::ALL[0], true, snail_ui::Language::English);
    let values = StreamersValues::default();
    assert!(!streamers_control_enabled(
        Control::SpaceDrag,
        values,
        0,
        false
    ));
    assert!(streamers_control_enabled(
        Control::SpaceDrag,
        values,
        0,
        true
    ));
    let hit = streamers_face::ControlHit {
        control: Control::SpaceDrag,
        stop: None,
    };
    let mut changes = Vec::new();
    streamers_press(&mut ui, LEFT, hit, values, 0.0, &mut changes);
    assert!(!ui.space_drag);
    assert_eq!(ui.space_drag_changed, Some(false));
    streamers_press(&mut ui, LEFT, hit, values, 0.1, &mut changes);
    assert!(ui.space_drag);
    assert_eq!(ui.space_drag_changed, Some(true));
    // Quest-local: nothing is asked of the PC.
    assert!(changes.is_empty());
}

#[test]
fn space_drag_bits_follow_the_menu_button_only_when_negotiated() {
    use crate::menu::menu_button::{DOUBLE_GAP_MS, HOLD_MS};
    let hold_bit = snail_core::touch_plus_buttons::SPACE_DRAG_HOLD as u16;
    let reset_bit = snail_core::touch_plus_buttons::SPACE_DRAG_RESET as u16;
    let with_menu = |ms: u64, left: u16| {
        let mut frame = input(ms, 0, 0.0);
        frame.inputs[LEFT] = Some(ControllerInputSnapshot {
            buttons_pressed: left,
            buttons_touched: left,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };
    let build = |negotiated: bool, switch_on: bool| {
        let remote = crate::remote_settings::RemoteSettingsHandle::default();
        remote.begin_streamers(true);
        remote.begin_space_drag(negotiated);
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(true);
        MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                space_drag: switch_on,
                ..QuestSettings::default()
            },
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote,
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap()
    };

    // Switch on and negotiated: hold -> HOLD while held, no monitor toggle.
    let mut menu = build(true, true);
    step(&mut menu, &with_menu(0, 0));
    let down = step(&mut menu, &with_menu(10, MENU));
    assert_eq!(down.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    let dragging = step(&mut menu, &with_menu(10 + HOLD_MS + 5, MENU));
    assert_eq!(
        dragging.forwarded_inputs[LEFT].unwrap().buttons_pressed,
        hold_bit
    );
    let after = step(&mut menu, &with_menu(600, 0));
    assert_eq!(after.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    assert!(!menu.vr_desktop_open);
    // Two quick taps: RESET for 250 ms, again without opening the monitor.
    step(&mut menu, &with_menu(1000, MENU));
    step(&mut menu, &with_menu(1060, 0));
    let second = step(&mut menu, &with_menu(1060 + DOUBLE_GAP_MS / 2, MENU));
    assert_eq!(
        second.forwarded_inputs[LEFT].unwrap().buttons_pressed,
        reset_bit
    );
    let later = step(&mut menu, &with_menu(1500, 0));
    assert_eq!(later.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    assert!(!menu.vr_desktop_open);

    // Switch off: the monitor answers instantly and no bit is ever set.
    let mut menu = build(true, false);
    let out = step(&mut menu, &with_menu(0, MENU));
    assert!(menu.vr_desktop_open);
    assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

    // Switch on but the PC did not negotiate it: same as off.
    let mut menu = build(false, true);
    let out = step(&mut menu, &with_menu(0, MENU));
    assert!(menu.vr_desktop_open);
    assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

    // Overlay unsupported (e.g. PC ran with --no-desktop) but SPACE_DRAG_V1 is
    // negotiated and enabled: space drag still works and Menu stays hidden from the game.
    let remote = crate::remote_settings::RemoteSettingsHandle::default();
    remote.begin_streamers(true);
    remote.begin_space_drag(true);
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(false);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings {
            space_drag: true,
            ..QuestSettings::default()
        },
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote,
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    step(&mut menu, &with_menu(0, 0));
    let down = step(&mut menu, &with_menu(10, MENU));
    assert_eq!(down.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    let dragging = step(&mut menu, &with_menu(10 + HOLD_MS + 5, MENU));
    assert_eq!(
        dragging.forwarded_inputs[LEFT].unwrap().buttons_pressed,
        hold_bit
    );
    assert!(!menu.vr_desktop_open);
}

#[test]
fn standalone_desktop_anchors_keyboard_below_screen_and_emits_key_events() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_keyboard_available(true);
    desktop.set_showing(Some(1));

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let screen_pose = RigidPose {
        position: [0.0, 1.5, -1.5],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let screen_size = [1.6, 0.9];
    let shape = DesktopShape::Quad {
        pose: screen_pose,
        size: screen_size,
    };
    let (kbd_pose, _) = geometry::keyboard_below_desktop(shape, keyboard::KEYBOARD_ASPECT);
    assert!(
        kbd_pose.position[1] < screen_pose.position[1] - screen_size[1] * 0.5,
        "keyboard must sit below the virtual screen bottom edge"
    );

    let aim_at_kbd = RigidPose {
        position: [
            kbd_pose.position[0],
            kbd_pose.position[1],
            kbd_pose.position[2] + 0.5,
        ],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let make_frame = |ms: u64, trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [None, Some(aim_at_kbd)],
        inputs: [
            Some(ControllerInputSnapshot::ZERO),
            Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: Some(shape),
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    let hover = step(&mut menu, &make_frame(10, 0.0));
    assert_eq!(layers(&hover), [KEYBOARD, BEAM, CURSOR]);
    let press = step(&mut menu, &make_frame(30, 0.85));
    assert!(!press.haptics.is_empty(), "key press gives haptic feedback");
    let down = desktop.take_key_event().expect("key down event queued");
    assert!(down.1, "first event is key down");
    step(&mut menu, &make_frame(60, 0.0));
    let up = desktop.take_key_event().expect("key up event queued");
    assert_eq!(up, (down.0, false));
}

#[test]
fn vrchat_overlay_keyboard_types_blocks_input_and_grabs_together_with_screen() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    desktop.set_keyboard_available(true);

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let make_frame = |ms: u64,
                      left_btn: u16,
                      right_aim: RigidPose,
                      right_trigger: f32,
                      right_grip: f32|
     -> OverlayFrameInput {
        OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                Some(RigidPose {
                    position: [-0.2, 1.2, -0.3],
                    orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                }),
                Some(right_aim),
            ],
            inputs: [
                Some(ControllerInputSnapshot {
                    buttons_pressed: left_btn,
                    buttons_touched: left_btn,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot {
                    trigger: right_trigger,
                    grip: right_grip,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        }
    };

    let aim_away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    // Open in-VR desktop overlay in VRChat with a left Menu tap.
    let opened = step(&mut menu, &make_frame(0, MENU, aim_away, 0.0, 0.0));
    step(&mut menu, &make_frame(60, 0, aim_away, 0.0, 0.0));
    assert!(menu.vr_desktop_open);
    assert_eq!(layers(&opened), [KEYBOARD, TOOLBAR]);

    // Aim directly at the anchored keyboard inside VRChat.
    let (kbd_pose, _) = geometry::keyboard_below_quad(
        menu.vr_desktop_pose,
        menu.vr_desktop_size,
        keyboard::KEYBOARD_ASPECT,
    );
    let aim_at_kbd = RigidPose {
        position: [
            kbd_pose.position[0],
            kbd_pose.position[1],
            kbd_pose.position[2] + 0.5,
        ],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let hover = step(&mut menu, &make_frame(360, 0, aim_at_kbd, 0.0, 0.0));
    assert_eq!(layers(&hover), [KEYBOARD, TOOLBAR, BEAM, CURSOR]);
    assert_eq!(
        hover.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO),
        "aiming at keyboard inside VRChat must block VRChat controller input"
    );

    // Press and release a key inside VRChat.
    let press = step(&mut menu, &make_frame(390, 0, aim_at_kbd, 0.85, 0.0));
    assert_eq!(
        press.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO)
    );
    let down = desktop.take_key_event().expect("key down in VRChat");
    assert!(down.1);
    step(&mut menu, &make_frame(420, 0, aim_at_kbd, 0.0, 0.0));
    let up = desktop.take_key_event().expect("key up in VRChat");
    assert_eq!(up, (down.0, false));

    // Grabbing the keyboard itself with grip moves screen + keyboard together.
    let screen_before = menu.vr_desktop_pose.position;
    let grab_start = step(&mut menu, &make_frame(460, 0, aim_at_kbd, 0.0, 0.8));
    assert!(menu.vr_desktop_grab.is_some());
    assert_eq!(layers(&grab_start), [KEYBOARD, TOOLBAR, BEAM]);
    let moved_aim = RigidPose {
        position: [
            aim_at_kbd.position[0] + 0.5,
            aim_at_kbd.position[1],
            aim_at_kbd.position[2],
        ],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let grabbing = step(&mut menu, &make_frame(490, 0, moved_aim, 0.0, 0.8));
    assert!(
        menu.vr_desktop_pose.position[0] > screen_before[0] + 0.25,
        "grabbing the keyboard must move the paired desktop screen with it"
    );
    let kbd_moved = grabbing
        .quads
        .iter()
        .find(|q| q.layer == KEYBOARD)
        .unwrap()
        .pose
        .position;
    assert!(kbd_moved[0] > kbd_pose.position[0] + 0.25);
    step(&mut menu, &make_frame(520, 0, moved_aim, 0.0, 0.0));
    assert!(menu.vr_desktop_grab.is_none());
}

/// Aim pose pointing straight at `target` from `distance` metres along +Z of
/// `quad_pose` (so the ray hits the front face head-on).
fn aim_at_point(quad_pose: RigidPose, target: [f32; 3], distance: f32) -> RigidPose {
    let normal = geometry::rotate(quad_pose.orientation, [0.0, 0.0, 1.0]);
    RigidPose {
        position: geometry::add(target, geometry::scale(normal, distance)),
        orientation: quad_pose.orientation,
    }
}

/// World position of a keyboard pixel `(px, py)` on `(kbd_pose, kbd_size)`.
fn kbd_pixel_world(kbd_pose: RigidPose, kbd_size: [f32; 2], px: f32, py: f32) -> [f32; 3] {
    let lx = (px / keyboard::KEYBOARD_WIDTH as f32 - 0.5) * kbd_size[0];
    let ly = (0.5 - py / keyboard::KEYBOARD_HEIGHT as f32) * kbd_size[1];
    geometry::add(
        kbd_pose.position,
        geometry::rotate(kbd_pose.orientation, [lx, ly, 0.0]),
    )
}

/// Menu wired to a desktop session showing monitor 1 with `POINTER_V1`.
fn desktop_menu() -> (MenuOverlay, DesktopHandle) {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_showing(Some(1));
    let menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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
    (menu, desktop)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DesktopEvent {
    Motion(f32),
    Button(PointerButtonId, bool),
}

/// One frame with the right laser yawed `deg` degrees off the screen
/// centre; returns what the PC receives, motion first (as `network.rs`
/// sends it), and the number of haptic pulses.
fn desktop_step(
    menu: &mut MenuOverlay,
    desktop: &DesktopHandle,
    ms: u64,
    deg: f32,
    trigger: f32,
) -> (Vec<DesktopEvent>, usize) {
    let shape = DesktopShape::Quad {
        pose: RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        },
        size: [1.6, 0.9],
    };
    let frame = OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [
            None,
            Some(RigidPose {
                position: [0.0, 1.5, 0.0],
                orientation: geometry::yaw_rotation(-deg.to_radians()),
            }),
        ],
        inputs: [
            Some(ControllerInputSnapshot::ZERO),
            Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: Some(shape),
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };
    let haptics = step(menu, &frame).haptics.len();
    let mut events = Vec::new();
    if let Some((_, u, _)) = desktop.take_pointer_motion() {
        events.push(DesktopEvent::Motion(u));
    }
    while let Some((button, pressed)) = desktop.take_pointer_button() {
        events.push(DesktopEvent::Button(button, pressed));
    }
    (events, haptics)
}

#[test]
fn a_jerky_laser_click_reaches_the_pc_as_a_clean_click() {
    let (mut menu, desktop) = desktop_menu();
    let mut ms = 0;
    let mut events = Vec::new();
    let mut haptics = 0;
    let mut run = |deg: f32, trigger: f32, events: &mut Vec<DesktopEvent>| {
        let (new, pulses) = desktop_step(&mut menu, &desktop, ms, deg, trigger);
        events.extend(new);
        haptics += pulses;
        ms += 14;
    };
    for _ in 0..10 {
        run(5.0, 0.0, &mut events);
    }
    let aimed = events.clone();
    assert!(matches!(aimed.last(), Some(DesktopEvent::Motion(u)) if *u > 0.55));
    events.clear();
    // The pull jerks the laser 1.5° and lasts ~0.1 s.
    for (deg, trigger) in [
        (5.5, 0.2),
        (6.0, 0.45),
        (6.5, 0.8),
        (6.5, 0.9),
        (6.5, 0.9),
        (6.5, 0.9),
        (6.2, 0.3),
        (6.0, 0.0),
    ] {
        run(deg, trigger, &mut events);
    }
    assert_eq!(
        events,
        vec![
            DesktopEvent::Button(PointerButtonId::Left, true),
            DesktopEvent::Button(PointerButtonId::Left, false),
        ],
        "a click without motion in between"
    );

    // Holding past HOLD_TO_DRAG selects: press, then motion, then release.
    events.clear();
    run(6.0, 0.9, &mut events);
    for k in 0..30 {
        run(6.0 + k as f32 * 0.05, 0.9, &mut events);
    }
    run(7.5, 0.0, &mut events);
    assert_eq!(haptics, 1, "one light tick when the drag starts");
    assert_eq!(
        events.first(),
        Some(&DesktopEvent::Button(PointerButtonId::Left, true))
    );
    assert_eq!(
        events.last(),
        Some(&DesktopEvent::Button(PointerButtonId::Left, false))
    );
    assert!(events.iter().any(|e| matches!(e, DesktopEvent::Motion(_))));
}

#[test]
fn aim_filter_and_click_stabilizer_work_together() {
    let (mut menu, desktop) = desktop_menu();
    let mut ms = 0_u64;
    let tau = core::f32::consts::TAU;

    // 1. Settle with realistic hand tremor for 0.5 s.
    for _ in 0..36 {
        let t = ms as f32 * 1e-3;
        let deg = 3.0 + 0.12 * (tau * 6.5 * t).sin() + 0.08 * (tau * 10.2 * t).sin();
        desktop_step(&mut menu, &desktop, ms, deg, 0.0);
        ms += 14;
    }

    // 2. Short jerky double-click amidst tremor -> 4 button events, zero motion between them.
    let mut events = Vec::new();
    for _ in 0..2 {
        for (jerk, trigger) in [
            (0.3, 0.25),
            (0.7, 0.45),
            (1.1, 0.8),
            (1.1, 0.9),
            (1.1, 0.9),
            (0.7, 0.3),
            (0.2, 0.0),
        ] {
            let t = ms as f32 * 1e-3;
            let tremor = 0.1 * (tau * 7.5 * t).sin();
            let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.0 + jerk + tremor, trigger);
            events.extend(new);
            ms += 14;
        }
        let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.2, 0.0);
        events.extend(new);
        ms += 14;
    }
    let buttons: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, DesktopEvent::Button(PointerButtonId::Left, _)))
        .collect();
    assert_eq!(buttons.len(), 4, "{events:?}");
    assert!(
        events.iter().all(|e| !matches!(e, DesktopEvent::Motion(_))),
        "double-click with tremor must stay on one pixel: {events:?}"
    );

    // 3. Hold to drag -> press, then motion, then release.
    events.clear();
    for k in 0..30 {
        let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.2 + k as f32 * 0.08, 0.9);
        events.extend(new);
        ms += 14;
    }
    let (new, _) = desktop_step(&mut menu, &desktop, ms, 5.6, 0.0);
    events.extend(new);
    assert_eq!(
        events.first(),
        Some(&DesktopEvent::Button(PointerButtonId::Left, true))
    );
    assert_eq!(
        events.last(),
        Some(&DesktopEvent::Button(PointerButtonId::Left, false))
    );
    assert!(events.iter().any(|e| matches!(e, DesktopEvent::Motion(_))));
}

#[test]
fn vr_desktop_edge_click_completes_when_jerk_leaves_screen_and_blocks_vrchat() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(true);
    desktop.set_pointer_available(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let make_frame = |ms: u64, yaw_deg: f32, trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose::IDENTITY),
        aim: [
            None,
            Some(RigidPose {
                position: [0.0, 0.0, 0.0],
                orientation: geometry::yaw_rotation(-yaw_deg.to_radians()),
            }),
        ],
        inputs: [
            None,
            Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    menu.open_vr_desktop(&make_frame(0, 0.0, 0.0), &mut OverlayFrameOutput::default());
    // Screen sits at z = -1.35 m with width = 1.4 m -> right edge is at atan(0.7/1.35) ≈ 27.4°.
    // Aim just inside the right edge (26.0°), then jerk off-screen (29.0°) as trigger pulls.
    let mut ms = 14_u64;
    for _ in 0..5 {
        step(&mut menu, &make_frame(ms, 26.0, 0.0));
        ms += 14;
    }
    let _ = desktop.take_pointer_motion();
    while desktop.take_pointer_button().is_some() {}

    let mut events = Vec::new();
    for (deg, trigger) in [
        (26.5, 0.25),
        (29.0, 0.45),
        (29.5, 0.85),
        (29.5, 0.90),
        (29.0, 0.20),
        (28.5, 0.0),
    ] {
        let out = step(&mut menu, &make_frame(ms, deg, trigger));
        if trigger >= 0.2 {
            assert_eq!(
                out.forwarded_inputs[RIGHT],
                Some(ControllerInputSnapshot::ZERO),
                "trigger during edge click must not leak to VRChat (deg={deg}, trigger={trigger})"
            );
        }
        if let Some((_, u, _)) = desktop.take_pointer_motion() {
            events.push(DesktopEvent::Motion(u));
        }
        while let Some((b, p)) = desktop.take_pointer_button() {
            events.push(DesktopEvent::Button(b, p));
        }
        ms += 14;
    }
    assert_eq!(
        events,
        vec![
            DesktopEvent::Button(PointerButtonId::Left, true),
            DesktopEvent::Button(PointerButtonId::Left, false),
        ],
        "edge click must complete cleanly even when jerk leaves the screen"
    );
}

#[test]
fn hand_switch_does_not_spuriously_prearm_cursor() {
    let (mut menu, desktop) = desktop_menu();
    let shape = DesktopShape::Quad {
        pose: RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        },
        size: [1.6, 0.9],
    };
    let two_hand_frame = |ms: u64, left_deg: f32, left_trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [
            Some(RigidPose {
                position: [0.0, 1.5, 0.0],
                orientation: geometry::yaw_rotation(-left_deg.to_radians()),
            }),
            Some(RigidPose {
                position: [0.0, 1.5, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
        ],
        inputs: [
            Some(ControllerInputSnapshot {
                trigger: left_trigger,
                ..ControllerInputSnapshot::ZERO
            }),
            Some(ControllerInputSnapshot::ZERO),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: Some(shape),
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    // Start pointing with right hand, then pull left trigger (0.8) to switch hands.
    step(&mut menu, &two_hand_frame(0, 0.0, 0.0));
    let _ = desktop.take_pointer_motion();
    step(&mut menu, &two_hand_frame(14, 0.0, 0.8));
    let _ = desktop.take_pointer_motion();
    // While wait_release is active (still holding 0.7), moving left hand must move cursor
    // immediately rather than freezing for 150 ms in PreArm.
    step(&mut menu, &two_hand_frame(28, 3.0, 0.7));
    assert!(
        desktop.take_pointer_motion().is_some(),
        "cursor must not freeze in PreArm while waiting for hand-switch release"
    );
}

#[test]
fn keyboard_hide_fades_releases_mods_shows_bubble_and_tap_restores() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_keyboard_available(true);
    desktop.set_showing(Some(1));

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let screen_pose = RigidPose {
        position: [0.0, 1.5, -1.5],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let screen_size = [1.6, 0.9];
    let shape = DesktopShape::Quad {
        pose: screen_pose,
        size: screen_size,
    };
    let anchor = KeyboardAnchor::below_desktop(shape);
    let layout = keyboard::build_layout();
    let ctrl_c = layout
        .iter()
        .find(|k| {
            matches!(
                k.kind,
                keyboard::KeyKind::StickyModifier {
                    code: keyboard::KEY_LEFTCTRL,
                    ..
                }
            )
        })
        .unwrap()
        .rect
        .center();
    let hide_c = keyboard::build_layout()
        .into_iter()
        .find(|k| k.kind == keyboard::KeyKind::Hide)
        .unwrap()
        .rect
        .center();

    let aim_ctrl = aim_at_point(
        anchor.kbd_pose,
        kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, ctrl_c.x, ctrl_c.y),
        0.5,
    );
    let aim_hide = aim_at_point(
        anchor.kbd_pose,
        kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, hide_c.x, hide_c.y),
        0.5,
    );
    let aim_bubble = aim_at_point(anchor.bubble_pose, anchor.bubble_pose.position, 0.5);

    let frame = |ms: u64, right_aim: RigidPose, trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [None, Some(right_aim)],
        inputs: [
            Some(ControllerInputSnapshot::ZERO),
            Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: Some(shape),
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    // Latch Ctrl, then click Hide -> Ctrl must be released immediately.
    step(&mut menu, &frame(10, aim_ctrl, 0.9));
    assert_eq!(
        desktop.take_key_event(),
        Some((keyboard::KEY_LEFTCTRL, true))
    );
    step(&mut menu, &frame(30, aim_ctrl, 0.0));
    step(&mut menu, &frame(50, aim_hide, 0.9));
    assert_eq!(
        desktop.take_key_event(),
        Some((keyboard::KEY_LEFTCTRL, false)),
        "Hide must release latched modifiers"
    );
    step(&mut menu, &frame(70, aim_hide, 0.0));

    // While it pours into the bubble (~150 ms in): the keyboard shrinks,
    // no key input is accepted, and no extra keyboard visual requests.
    let visual_after_hide = menu.last_keyboard_visual.clone();
    let full_size = KeyboardAnchor::below_desktop(shape).kbd_size;
    let fading = step(&mut menu, &frame(200, aim_ctrl, 0.9));
    let kbd_quad = fading.quads.iter().find(|q| q.layer == KEYBOARD).unwrap();
    assert!(kbd_quad.size[1] < full_size[1] * 0.95, "{kbd_quad:?}");
    assert!(kbd_quad.opacity > 0.0);
    assert!(
        desktop.take_key_event().is_none(),
        "no key events during fade"
    );
    assert_eq!(menu.last_keyboard_visual, visual_after_hide);

    // The bubble forms under the last of the keyboard, then stays alone.
    let mut ms = 240;
    let mut overlapped = false;
    let hidden = loop {
        let out = step(&mut menu, &frame(ms, aim_bubble, 0.0));
        let bubble = out.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE);
        let keyboard = out.quads.iter().any(|q| q.layer == KEYBOARD);
        overlapped |= bubble && keyboard;
        if menu.keyboard_presence.is_hidden() {
            break out;
        }
        ms += 20;
        assert!(ms < 700, "bubble never appeared");
    };
    assert!(overlapped, "the keyboard pours into a bubble already there");
    assert!(!hidden.quads.iter().any(|q| q.layer == KEYBOARD));
    assert!(hidden.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE));

    // Tap bubble -> haptic + fade back in -> KEYBOARD opaque again.
    let tap = step(&mut menu, &frame(ms + 20, aim_bubble, 0.9));
    assert!(!tap.haptics.is_empty(), "tapping bubble gives haptic pulse");
    let rising = step(&mut menu, &frame(ms + 80, aim_bubble, 0.0));
    let kbd_in = rising.quads.iter().find(|q| q.layer == KEYBOARD).unwrap();
    assert!(kbd_in.opacity > 0.0 && kbd_in.opacity < 1.0);
    assert!(
        kbd_in.size[1] < full_size[1],
        "still materializing: {kbd_in:?}"
    );

    let mut t = ms + 120;
    let restored = loop {
        let out = step(&mut menu, &frame(t, aim_bubble, 0.0));
        if let Some(q) = out.quads.iter().find(|q| q.layer == KEYBOARD) {
            if (q.opacity - 1.0).abs() < 1e-4 && (q.size[1] - full_size[1]).abs() < 1e-4 {
                break out;
            }
        }
        t += 40;
        assert!(t < ms + 700, "keyboard never finished restoring");
    };
    assert!(!restored.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE));
}

#[test]
fn vrchat_bubble_blocks_input_follows_screen_and_grabs_screen() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    desktop.set_keyboard_available(true);

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let aim_away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    let make_frame =
        |ms: u64, left_btn: u16, right_aim: RigidPose, right_grip: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [Some(aim_away), Some(right_aim)],
            inputs: [
                Some(ControllerInputSnapshot {
                    buttons_pressed: left_btn,
                    buttons_touched: left_btn,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot {
                    grip: right_grip,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        };

    // Open VR desktop with a Menu tap, then collapse keyboard to bubble.
    step(&mut menu, &make_frame(0, MENU, aim_away, 0.0));
    step(&mut menu, &make_frame(60, 0, aim_away, 0.0));
    assert!(menu.vr_desktop_open);

    menu.begin_hide_keyboard();
    let mut ms = 360;
    for _ in 0..14 {
        step(&mut menu, &make_frame(ms, 0, aim_away, 0.0));
        ms += 40;
    }
    assert!(menu.keyboard_presence.is_hidden());

    // Aim at bubble inside VRChat -> blocks right hand input and renders bubble + beam + cursor.
    let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
    let aim_bubble = aim_at_point(anchor.bubble_pose, anchor.bubble_pose.position, 0.5);
    let hovered = step(&mut menu, &make_frame(ms, 0, aim_bubble, 0.0));
    assert_eq!(layers(&hovered), [KEYBOARD_BUBBLE, TOOLBAR, BEAM, CURSOR]);
    assert_eq!(
        hovered.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO),
        "aiming at bubble in VRChat must block VRChat input"
    );

    // Grip over bubble grabs and moves screen + bubble together.
    let screen_before = menu.vr_desktop_pose.position;
    let bubble_before = hovered
        .quads
        .iter()
        .find(|q| q.layer == KEYBOARD_BUBBLE)
        .unwrap()
        .pose
        .position;
    ms += 20;
    let grab_start = step(&mut menu, &make_frame(ms, 0, aim_bubble, 0.85));
    assert!(menu.vr_desktop_grab.is_some());
    assert_eq!(layers(&grab_start), [KEYBOARD_BUBBLE, TOOLBAR, BEAM]);
    let moved_aim = RigidPose {
        position: [
            aim_bubble.position[0] + 0.5,
            aim_bubble.position[1],
            aim_bubble.position[2],
        ],
        orientation: aim_bubble.orientation,
    };
    ms += 20;
    let grabbing = step(&mut menu, &make_frame(ms, 0, moved_aim, 0.85));
    assert!(menu.vr_desktop_pose.position[0] > screen_before[0] + 0.25);
    let bubble_after = grabbing
        .quads
        .iter()
        .find(|q| q.layer == KEYBOARD_BUBBLE)
        .unwrap()
        .pose
        .position;
    assert!(
        bubble_after[0] > bubble_before[0] + 0.25,
        "bubble must follow grabbed screen"
    );
}

#[test]
fn two_hands_type_without_losing_first_press_emit_two_lasers_and_preserve_mouse() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_keyboard_available(true);
    desktop.set_showing(Some(1));

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let screen_pose = RigidPose {
        position: [0.0, 1.5, -1.5],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let screen_size = [1.6, 0.9];
    let shape = DesktopShape::Quad {
        pose: screen_pose,
        size: screen_size,
    };
    let anchor = KeyboardAnchor::below_desktop(shape);
    let layout = keyboard::build_layout();
    let h_c = layout
        .iter()
        .find(|k| matches!(k.kind, keyboard::KeyKind::Normal(keyboard::KEY_H)))
        .unwrap()
        .rect
        .center();
    let i_c = layout
        .iter()
        .find(|k| matches!(k.kind, keyboard::KeyKind::Normal(keyboard::KEY_I)))
        .unwrap()
        .rect
        .center();

    let aim_h = aim_at_point(
        anchor.kbd_pose,
        kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, h_c.x, h_c.y),
        0.5,
    );
    let aim_i = aim_at_point(
        anchor.kbd_pose,
        kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, i_c.x, i_c.y),
        0.5,
    );
    let aim_screen = aim_at_point(screen_pose, screen_pose.position, 0.5);

    let frame =
        |ms: u64, left_aim: RigidPose, left_trig: f32, right_aim: RigidPose, right_trig: f32| {
            OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [Some(left_aim), Some(right_aim)],
                inputs: [
                    Some(ControllerInputSnapshot {
                        trigger: left_trig,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(ControllerInputSnapshot {
                        trigger: right_trig,
                        ..ControllerInputSnapshot::ZERO
                    }),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
                desktop_shape: Some(shape),
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
                android_gamepad: None,
            }
        };

    // 1. Both hands on keyboard -> [KEYBOARD, BEAM, BEAM_2, CURSOR, CURSOR_2].
    let both_hover = step(&mut menu, &frame(10, aim_i, 0.0, aim_h, 0.0));
    assert_eq!(
        layers(&both_hover),
        [KEYBOARD, BEAM, BEAM_2, CURSOR, CURSOR_2]
    );

    // 2. Regression test: right presses H, releases; left presses I immediately ->
    //    H↓ H↑ I↓ I↑ without losing I, and right stays hovered.
    step(&mut menu, &frame(20, aim_i, 0.0, aim_h, 0.9));
    step(&mut menu, &frame(30, aim_i, 0.0, aim_h, 0.0));
    step(&mut menu, &frame(40, aim_i, 0.9, aim_h, 0.0));
    step(&mut menu, &frame(50, aim_i, 0.0, aim_h, 0.0));

    let mut keys = Vec::new();
    while let Some(ev) = desktop.take_key_event() {
        keys.push(ev);
    }
    assert_eq!(
        keys,
        vec![
            (keyboard::KEY_H, true),
            (keyboard::KEY_H, false),
            (keyboard::KEY_I, true),
            (keyboard::KEY_I, false),
        ]
    );
    assert!(
        menu.keyboard.visual_state().hovered[RIGHT].is_some(),
        "right hand keeps hover while left types"
    );

    // 3. Mouse rule: right on keyboard, left on screen -> left owns mouse,
    //    pulling right trigger on keyboard must NOT steal mouse from left.
    step(&mut menu, &frame(60, aim_screen, 0.0, aim_h, 0.0));
    assert_eq!(menu.pointer.hand(), LEFT);
    step(&mut menu, &frame(70, aim_screen, 0.9, aim_h, 0.0));
    assert!(menu.desktop_left, "left clicks/drags mouse on screen");
    step(&mut menu, &frame(80, aim_screen, 0.9, aim_h, 0.9));
    assert_eq!(
        menu.pointer.hand(),
        LEFT,
        "right typing on keyboard must not steal mouse from left"
    );
    assert!(menu.desktop_left, "left mouse drag stays alive");
    assert_eq!(desktop.take_key_event(), Some((keyboard::KEY_H, true)));
}

#[test]
fn vrchat_two_hands_block_each_hand_independently() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    desktop.set_keyboard_available(true);

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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

    let aim_away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    let make_frame = |ms: u64,
                      left_btn: u16,
                      left_aim: RigidPose,
                      right_aim: RigidPose,
                      left_trig: f32,
                      right_trig: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [Some(left_aim), Some(right_aim)],
        inputs: [
            Some(ControllerInputSnapshot {
                buttons_pressed: left_btn,
                buttons_touched: left_btn,
                trigger: left_trig,
                ..ControllerInputSnapshot::ZERO
            }),
            Some(ControllerInputSnapshot {
                trigger: right_trig,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    // Open VR desktop.
    step(
        &mut menu,
        &make_frame(0, MENU, aim_away, aim_away, 0.0, 0.0),
    );
    step(&mut menu, &make_frame(60, 0, aim_away, aim_away, 0.0, 0.0));
    assert!(menu.vr_desktop_open);

    let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
    let aim_kbd = aim_at_point(anchor.kbd_pose, anchor.kbd_pose.position, 0.5);

    // Both hands on keyboard -> both blocked, both beams/cursors shown.
    let both = step(&mut menu, &make_frame(360, 0, aim_kbd, aim_kbd, 0.0, 0.0));
    assert_eq!(
        layers(&both),
        [KEYBOARD, TOOLBAR, BEAM, BEAM_2, CURSOR, CURSOR_2]
    );
    assert_eq!(
        both.forwarded_inputs[LEFT],
        Some(ControllerInputSnapshot::ZERO)
    );
    assert_eq!(
        both.forwarded_inputs[RIGHT],
        Some(ControllerInputSnapshot::ZERO)
    );

    // Left on keyboard, right away -> only left blocked; right trigger passes through.
    let one = step(&mut menu, &make_frame(400, 0, aim_kbd, aim_away, 0.0, 0.8));
    assert_eq!(
        one.forwarded_inputs[LEFT],
        Some(ControllerInputSnapshot::ZERO)
    );
    assert_eq!(one.forwarded_inputs[RIGHT].unwrap().trigger, 0.8);
}

#[test]
fn a_trembling_hand_sends_a_steadier_desktop_cursor() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_showing(Some(1));
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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
    let shape = DesktopShape::Quad {
        pose: RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        },
        size: [1.6, 0.9],
    };
    // Where a yaw of `deg` lands on the screen (u), without smoothing.
    let raw_u = |deg: f32| 0.5 + 1.5 * deg.to_radians().tan() / 1.6;
    let tau = core::f32::consts::TAU;
    let (mut raw_dev, mut sent_dev) = (Vec::new(), Vec::new());
    let mut sent_u = raw_u(5.0);
    for k in 0..288_u64 {
        let t = k as f32 / 72.0;
        let deg = 5.0
            + 0.12 * (tau * 6.3 * t).sin()
            + 0.09 * (tau * 9.1 * t + 1.0).sin()
            + 0.07 * (tau * 11.7 * t + 2.0).sin();
        let frame = OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, k * 1_000_000_000 / 72),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                None,
                Some(RigidPose {
                    position: [0.0, 1.5, 0.0],
                    orientation: geometry::yaw_rotation(-deg.to_radians()),
                }),
            ],
            inputs: [Some(ControllerInputSnapshot::ZERO); 2],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        };
        step(&mut menu, &frame);
        if let Some((_, u, _)) = desktop.take_pointer_motion() {
            sent_u = u;
        }
        if t > 1.0 {
            raw_dev.push(raw_u(deg) - raw_u(5.0));
            sent_dev.push(sent_u - raw_u(5.0));
        }
    }
    let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
    let ratio = rms(&sent_dev) / rms(&raw_dev);
    assert!(
        ratio <= 0.5,
        "cursor kept {:.0} % of the tremor",
        ratio * 100.0
    );
}

#[test]
fn vr_desktop_shape_only_curves_when_native_layer_is_showing() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_overlay_available(true);
    desktop.layer().begin_session(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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
    menu.vr_desktop_curved = true;
    assert!(matches!(menu.vr_desktop_shape(), DesktopShape::Quad { .. }));

    desktop
        .layer()
        .set_stream(Some(crate::desktop_layer::LayerStream {
            stream_id: 7,
            config_revision: 1,
            codec: snail_codec::VideoCodec::Hevc,
            width: 1920,
            height: 1080,
        }));
    desktop.layer().set_open(true);
    desktop.layer().rendered(1);
    assert!(matches!(
        menu.vr_desktop_shape(),
        DesktopShape::Cylinder { .. }
    ));
}

#[test]
fn free_rotate_grab_tilts_rolls_preserves_and_recenter_resets() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();

    let head_pose = RigidPose {
        position: [0.0, 1.6, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let make_frame =
        |ms: u64, left_btn: u16, right_aim: RigidPose, right_grip: f32, stick_x: f32| {
            OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(head_pose),
                aim: [
                    Some(RigidPose {
                        position: [0.2, 1.5, -0.3],
                        orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                    }),
                    Some(right_aim),
                ],
                inputs: [
                    Some(ControllerInputSnapshot {
                        buttons_pressed: left_btn,
                        buttons_touched: left_btn,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(ControllerInputSnapshot {
                        grip: right_grip,
                        thumbstick: [stick_x, 0.0],
                        ..ControllerInputSnapshot::ZERO
                    }),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
                desktop_shape: None,
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
                android_gamepad: None,
            }
        };

    let mut output = OverlayFrameOutput::default();
    // Open VR desktop overlay and enable 3D free-rotation mode.
    let away_aim = RigidPose {
        position: [0.0, 1.5, 0.0],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    step(&mut menu, &make_frame(0, MENU, away_aim, 0.0, 0.0));
    step(&mut menu, &make_frame(50, 0, away_aim, 0.0, 0.0));
    assert!(menu.vr_desktop_open);

    menu.apply_toolbar_action(
        desktop_toolbar::ToolbarAction::ToggleRotate,
        RIGHT,
        &make_frame(60, 0, away_aim, 0.0, 0.0),
        0.06,
        &mut output,
    );
    assert!(menu.vr_desktop_free_orient);

    let screen_aim = aim_at_point(menu.vr_desktop_pose, menu.vr_desktop_pose.position, 0.6);
    step(&mut menu, &make_frame(80, 0, screen_aim, 0.9, 0.0));
    assert!(menu.vr_desktop_grab.is_some());

    // Rotate controller pitch +35° and push thumbstick right to roll.
    let pitched_aim = RigidPose {
        position: screen_aim.position,
        orientation: geometry::mul_quat(
            screen_aim.orientation,
            geometry::pitch_rotation(35.0_f32.to_radians()),
        ),
    };
    step(&mut menu, &make_frame(200, 0, pitched_aim, 0.9, 1.0));
    // Release grip and toggle Rotate off: pose stays pitched/rolled.
    step(&mut menu, &make_frame(240, 0, pitched_aim, 0.0, 0.0));
    let oriented_pose = menu.vr_desktop_pose;
    let forward = geometry::rotate(oriented_pose.orientation, [0.0, 0.0, 1.0]);
    let right_vec = geometry::rotate(oriented_pose.orientation, [1.0, 0.0, 0.0]);
    assert!(
        forward[1].abs() > 0.25,
        "screen pitch must persist: {forward:?}"
    );
    assert!(
        right_vec[1].abs() > 0.05,
        "screen Z-roll must persist: {right_vec:?}"
    );

    menu.apply_toolbar_action(
        desktop_toolbar::ToolbarAction::ToggleRotate,
        RIGHT,
        &make_frame(260, 0, pitched_aim, 0.0, 0.0),
        0.26,
        &mut output,
    );
    assert!(!menu.vr_desktop_free_orient);
    assert_eq!(menu.vr_desktop_pose.orientation, oriented_pose.orientation);

    // Recenter resets free-rotation and restores upright screen orientation.
    menu.recenter_vr_desktop(&make_frame(280, 0, pitched_aim, 0.0, 0.0));
    assert!(!menu.vr_desktop_free_orient);
    let reset_right = geometry::rotate(menu.vr_desktop_pose.orientation, [1.0, 0.0, 0.0]);
    assert!(
        reset_right[1].abs() < 1e-3,
        "Recenter must level the screen: {reset_right:?}"
    );
}

#[test]
fn centered_keyboard_bubble_morphs_on_hover_and_restores_keyboard_on_tap() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    desktop.set_keyboard_available(true);

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();

    let make_frame = |ms: u64, right_aim: RigidPose, right_trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [None, Some(right_aim)],
        inputs: [
            None,
            Some(ControllerInputSnapshot {
                trigger: right_trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };

    let away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    menu.open_vr_desktop(
        &make_frame(0, away, 0.0),
        &mut OverlayFrameOutput::default(),
    );
    menu.begin_hide_keyboard();

    let mut ms = 20_u64;
    for _ in 0..16 {
        step(&mut menu, &make_frame(ms, away, 0.0));
        ms += 40;
    }
    assert!(menu.keyboard_presence.is_hidden());
    assert_eq!(
        menu.last_keyboard_bubble_visual
            .map(|v| (v.hovered, v.morph_step)),
        Some((false, 0))
    );

    let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
    let centered_bubble_world = anchor.bubble_pose.position;
    assert!(
        (centered_bubble_world[0] - menu.vr_desktop_pose.position[0]).abs() < 1e-4,
        "keyboard bubble must be horizontally centered beneath the desktop"
    );
    let aim_bubble = aim_at_point(anchor.bubble_pose, centered_bubble_world, 0.5);

    // Hover smoothly morphs the Rocío orb -> pill (`morph_step` reaches `KEYBOARD_BUBBLE_MORPH_STEPS`).
    let mut morphed = false;
    let mut last_out = OverlayFrameOutput::default();
    for _ in 0..20 {
        last_out = step(&mut menu, &make_frame(ms, aim_bubble, 0.0));
        if let Some(vis) = menu.last_keyboard_bubble_visual {
            if vis.hovered && vis.morph_step == keyboard::KEYBOARD_BUBBLE_MORPH_STEPS {
                morphed = true;
                break;
            }
        }
        ms += 35;
    }
    assert!(
        morphed,
        "bubble hover must settle at full pill morph: {:?}",
        menu.last_keyboard_bubble_visual
    );
    let bq = last_out
        .quads
        .iter()
        .find(|q| q.layer == KEYBOARD_BUBBLE)
        .expect("bubble quad emitted");
    assert!(
        bq.size[0] > bq.size[1] * 2.0,
        "pill quad covers 448x160 sprite"
    );

    // Trigger tap toggles the virtual keyboard back open.
    step(&mut menu, &make_frame(ms + 20, aim_bubble, 0.9));
    step(&mut menu, &make_frame(ms + 40, aim_bubble, 0.0));
    assert!(menu.keyboard_presence.is_showing_or_shown());
}

#[test]
fn retractable_toolbar_glides_on_top_zone_and_drawers_remain_hover_only() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);

    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();

    let make_frame = |ms: u64, right_aim: RigidPose, right_trigger: f32| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [None, Some(right_aim)],
        inputs: [
            None,
            Some(ControllerInputSnapshot {
                trigger: right_trigger,
                ..ControllerInputSnapshot::ZERO
            }),
        ],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: false,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };
    let away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    menu.open_vr_desktop(
        &make_frame(0, away, 0.0),
        &mut OverlayFrameOutput::default(),
    );
    assert_eq!(menu.toolbar_frame.reveal_step, 16);

    // After idle grace + close ramp (~3.0 s), toolbar retracts to resting 5 px hairline.
    let mut ms = 100_u64;
    for _ in 0..30 {
        step(&mut menu, &make_frame(ms, away, 0.0));
        ms += 100;
    }
    assert_eq!(menu.toolbar_frame.reveal_step, 0);
    assert!(!menu.toolbar_frame.accepts_input);

    // Aiming at the top-bezel reveal zone glides the toolbar open again.
    let (reveal_pose, _) = menu.vr_desktop_toolbar_reveal_quad();
    let aim_reveal = aim_at_point(reveal_pose, reveal_pose.position, 0.6);
    for _ in 0..8 {
        step(&mut menu, &make_frame(ms, aim_reveal, 0.0));
        ms += 40;
    }
    assert_eq!(menu.toolbar_frame.reveal_step, 16);
    assert!(menu.toolbar_frame.accepts_input);

    // Hover Anclaje valve pixel inside the toolbar rail: Anchor drawer opens strictly on hover.
    let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
    let state = menu.toolbar_state();
    let mut anchor_px = None;
    for x in (150..850).step_by(16) {
        if matches!(
            desktop_toolbar::hit_test(&state, x as f32, 164.0),
            Some(desktop_toolbar::ToolbarHover::AnchorValve)
        ) {
            anchor_px = Some(x as f32);
            break;
        }
    }
    let anchor_px = anchor_px.expect("Anclaje valve present in rail");
    let local_x = (anchor_px / desktop_toolbar::TOOLBAR_WIDTH as f32 - 0.5) * tb_size[0];
    let local_y = (0.5 - 164.0 / desktop_toolbar::TOOLBAR_HEIGHT as f32) * tb_size[1];
    let valve_world = geometry::add(
        tb_pose.position,
        geometry::rotate(tb_pose.orientation, [local_x, local_y, 0.0]),
    );
    let aim_valve = aim_at_point(tb_pose, valve_world, 0.6);

    for _ in 0..8 {
        step(&mut menu, &make_frame(ms, aim_valve, 0.0));
        ms += 40;
    }
    assert_eq!(menu.toolbar_frame.anchor_step, 12);
    // Even if clicked, moving the laser away closes the drawer after leave grace (never pinned!).
    step(&mut menu, &make_frame(ms, aim_valve, 0.9));
    ms += 20;
    step(&mut menu, &make_frame(ms, aim_valve, 0.0));
    for _ in 0..16 {
        step(&mut menu, &make_frame(ms, away, 0.0));
        ms += 40;
    }
    assert_eq!(
        menu.toolbar_frame.anchor_step, 0,
        "Anclaje drawer must never stay pinned after hover leaves"
    );

    // Even with Rotate active, looking away allows the toolbar to auto-retract.
    menu.vr_desktop_free_orient = true;
    for _ in 0..30 {
        step(&mut menu, &make_frame(ms, away, 0.0));
        ms += 100;
    }
    assert_eq!(
        menu.toolbar_frame.reveal_step, 0,
        "toolbar must still auto-hide when Rotate is toggled on"
    );
}

#[test]
fn watch_b_expands_to_menu_b_and_drags_brightness_slider() {
    let mut menu = overlay_right_watch(3.0);
    let position = [0.05, 1.32, -0.25];
    let eye = [0.0, 1.6, 0.0];
    let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
    let x = to_eye;
    let z = [1.0, 0.0, 0.0];
    let y = geometry::normalize(geometry::cross(z, x)).unwrap();
    let wrist_aim = RigidPose {
        position,
        orientation: geometry::from_axes(x, y, z),
    };
    let placed = menu
        .watch
        .place(
            wrist_aim,
            RigidPose {
                position: eye,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
    let aim_layer_px = |px: f32, py: f32| {
        let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
        let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
        let pt = offset_pose(placed.layer_pose, right, down).position;
        RigidPose {
            position: geometry::add(pt, geometry::scale(normal, 0.3)),
            orientation: placed.layer_pose.orientation,
        }
    };
    let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
        let mut f = input(ms, 0, 0.0);
        f.goo_available = true;
        f.head = Some(head);
        f.aim[RIGHT] = Some(wrist_aim);
        f.aim[LEFT] = aim;
        f.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger,
            ..ControllerInputSnapshot::ZERO
        });
        f
    };

    // Wait for Watch B atlas + gaze show.
    let mut ms = 300_u64;
    let started = std::time::Instant::now();
    loop {
        let out = step(&mut menu, &make_frame(ms, None, 0.0));
        if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    ms += 1_000;

    // Tap Watch B capsule left status zone to morph smoothly into Menú B.
    let aim_capsule = aim_layer_px(
        watch::COLLAPSED_SHELL.x + 80.0,
        watch::COLLAPSED_SHELL.center().y,
    );
    step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
    assert!(menu.watch.is_expanded());
    ms += 60;
    for _ in 0..20 {
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        ms += 40;
    }
    assert!(menu.watch.morph_progress(ms as f64 / 1000.0) > 0.95);

    // Drag Brightness slider inside Menú B to set 45%.
    let (target_x, slider_y) = if vision_watch::ENABLED {
        let br = vision_watch::brightness_rect(false);
        (
            watch::DASHBOARD_ORIGIN_PX.x + br.center().x,
            watch::DASHBOARD_ORIGIN_PX.y + br.bottom() - br.h * (25.0 / 80.0),
        )
    } else {
        (
            watch::DASHBOARD_ORIGIN_PX.x
                + watch_face::BRIGHTNESS_SLIDER_RECT.x
                + watch_face::BRIGHTNESS_SLIDER_RECT.w * (25.0 / 80.0),
            watch::DASHBOARD_ORIGIN_PX.y + watch_face::BRIGHTNESS_SLIDER_RECT.center().y,
        )
    };
    let aim_slider = aim_layer_px(target_x, slider_y);
    step(&mut menu, &make_frame(ms, Some(aim_slider), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(aim_slider), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(aim_slider), 0.0));
    assert!(
        (menu.brightness.percent() - 45.0).abs() <= 2.0,
        "brightness slider should update menu.brightness: {}",
        menu.brightness.percent()
    );
}

#[test]
fn gpu_toolbar_emits_goo_quad_when_goo_available_and_animates_drawers() {
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    desktop.set_overlay_available(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: Some(MenuLinks {
            connection: crate::connection::ConnectionStatusHandle::new(None),
            remote: crate::remote_settings::RemoteSettingsHandle::default(),
            target: crate::connection::ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop),
            overlay_ex: None,
            pairing: None,
        }),
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let aim_at = |target: geometry::Vec3| RigidPose {
        position: [target[0], target[1], target[2] + 0.6],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    let make_frame = |ms: u64, right_aim: RigidPose| OverlayFrameInput {
        display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        focused: true,
        head: Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        }),
        aim: [None, Some(right_aim)],
        inputs: [None, Some(ControllerInputSnapshot::ZERO)],
        display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
        desktop_shape: None,
        grip: [None; 2],
        goo_available: true,
        opacity_available: true,
        optical_hands: [None; 2],
        glass_blur_gpu_us: 0,
        glass_blur_source: false,
        android_gamepad: None,
    };
    let away = RigidPose {
        position: [0.1, 1.5, -0.3],
        orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
    };
    assert_eq!(menu.goo_layer_specs().len(), 4);
    menu.open_vr_desktop(&make_frame(0, away), &mut OverlayFrameOutput::default());

    let mut ms = 20_u64;
    let started = std::time::Instant::now();
    let out = loop {
        let out = step(&mut menu, &make_frame(ms, away));
        if out.goo.iter().any(|q| q.layer == GOO_TOOLBAR) || started.elapsed().as_secs() > 5 {
            break out;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 16;
    };
    assert!(
        out.goo.iter().any(|q| q.layer == GOO_TOOLBAR),
        "GOO_TOOLBAR should render on GPU Goo layer when goo_available is true"
    );
    assert!(
        !out.quads.iter().any(|q| q.layer == TOOLBAR),
        "CPU TOOLBAR quad must not double-draw alongside GOO_TOOLBAR"
    );

    // Hover Anclaje valve -> Anchor drawer smoothly animates open at native frame rate.
    let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
    let state = menu.toolbar_state();
    let mut anchor_px = None;
    for x in (150..850).step_by(16) {
        if matches!(
            desktop_toolbar::hit_test(&state, x as f32, 164.0),
            Some(desktop_toolbar::ToolbarHover::AnchorValve)
        ) {
            anchor_px = Some(x as f32);
            break;
        }
    }
    let anchor_px = anchor_px.expect("Anclaje valve present in rail");
    let local_x = (anchor_px / desktop_toolbar::TOOLBAR_WIDTH as f32 - 0.5) * tb_size[0];
    let local_y = (0.5 - 164.0 / desktop_toolbar::TOOLBAR_HEIGHT as f32) * tb_size[1];
    let valve_world = geometry::add(
        tb_pose.position,
        geometry::rotate(tb_pose.orientation, [local_x, local_y, 0.0]),
    );
    step(&mut menu, &make_frame(ms, aim_at(valve_world)));
    ms += 120;
    let mid = step(&mut menu, &make_frame(ms, aim_at(valve_world)));
    assert!(
        menu.toolbar_frame.anchor > 0.0 && menu.toolbar_frame.anchor < 1.0,
        "spring should animate smoothly mid-flight: {}",
        menu.toolbar_frame.anchor
    );
    assert!(mid.goo.iter().any(|q| q.layer == GOO_TOOLBAR));
}

#[test]
fn curved_desktop_toolbar_offsets_in_front_of_sagitta_and_never_steals_screen_hits() {
    let mut menu = overlay(3.0);
    menu.vr_desktop_curved = true;
    menu.vr_desktop_pose = RigidPose {
        position: [0.0, 1.5, -1.2],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    menu.vr_desktop_size = [1.8, 1.0];

    let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
    let (rev_pose, rev_size) = menu.vr_desktop_toolbar_reveal_quad();
    assert!(
        tb_pose.position[2] > menu.vr_desktop_pose.position[2] + 0.015,
        "curved toolbar must shift toward user (+Z) ahead of cylinder edge sagitta"
    );
    assert!(
        rev_pose.position[1] - rev_size[1] * 0.5
            >= menu.vr_desktop_pose.position[1] + menu.vr_desktop_size[1] * 0.5 - 1e-4,
        "reveal zone must stay strictly above top bezel of desktop"
    );
    assert!(
        tb_pose.position[1] - tb_size[1] * 0.5
            > menu.vr_desktop_pose.position[1] + menu.vr_desktop_size[1] * 0.5,
        "toolbar body must stay above desktop top edge"
    );

    let shape = snail_openxr_client::surface_layer_cylinder_shape(
        menu.vr_desktop_pose,
        menu.vr_desktop_size,
    );
    // Ray aiming directly into the upper-right area of the curved cylinder must hit Screen, never Toolbar.
    let origin = [0.0_f32, 1.5, 0.0];
    let screen_pt = [0.65_f32, 1.95, -1.0];
    let dir = geometry::normalize(geometry::sub(screen_pt, origin)).unwrap();
    let screen_hit = geometry::ray_hit_desktop(origin, dir, shape);
    assert!(screen_hit.is_some());

    // Construct an orientation whose -Z axis points along `dir`.
    let forward = dir;
    let back = geometry::scale(forward, -1.0);
    let right = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let up = geometry::cross(back, right);
    let mut frame = input(100, 0, 0.0);
    frame.aim[RIGHT] = Some(RigidPose {
        position: origin,
        orientation: geometry::from_axes(right, up, back),
    });
    let tb_state = menu.toolbar_state();
    let tb_frame = desktop_toolbar::ToolbarPresenceFrame {
        reveal: 1.0,
        anchor: 0.0,
        screen: 0.0,
        reveal_step: 16,
        anchor_step: 0,
        screen_step: 0,
        visible: true,
        accepts_input: true,
    };
    let targets = classify_desktop_targets(
        &frame,
        shape,
        None,
        None,
        None,
        Some((tb_pose, tb_size, &tb_state, tb_frame)),
        None,
        None,
    );
    assert!(
        matches!(targets[RIGHT], DesktopTarget::Screen(_)),
        "curved screen hit must win over toolbar behind curved wings: {:?}",
        targets[RIGHT]
    );
}

#[test]
fn watch_notifications_toggle_scroll_and_swipe_to_dismiss() {
    let mut menu = overlay_right_watch(3.0);
    let ex = crate::overlay_ex::OverlayExHandle::default();
    for id in 1..=6_u32 {
        ex.push_notification(crate::overlay_ex::VrNotificationItem {
            id,
            timeout_ms: 4000,
            urgency: 1,
            app_name: format!("App{id}"),
            title: format!("Title {id}"),
            body: format!("Notification body #{id}"),
            received_at: std::time::Instant::now(),
        });
    }
    menu.overlay_ex = Some(ex.clone());

    let position = [0.05, 1.32, -0.25];
    let eye = [0.0, 1.6, 0.0];
    let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
    let x = to_eye;
    let z = [1.0, 0.0, 0.0];
    let y = geometry::normalize(geometry::cross(z, x)).unwrap();
    let wrist_aim = RigidPose {
        position,
        orientation: geometry::from_axes(x, y, z),
    };
    let placed = menu
        .watch
        .place(
            wrist_aim,
            RigidPose {
                position: eye,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
    let aim_layer_px = |px: f32, py: f32| {
        let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
        let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
        let pt = offset_pose(placed.layer_pose, right, down).position;
        RigidPose {
            position: geometry::add(pt, geometry::scale(normal, 0.3)),
            orientation: placed.layer_pose.orientation,
        }
    };
    let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
        let mut f = input(ms, 0, 0.0);
        f.goo_available = true;
        f.head = Some(head);
        f.aim[RIGHT] = Some(wrist_aim);
        f.aim[LEFT] = aim;
        f.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger,
            ..ControllerInputSnapshot::ZERO
        });
        f
    };

    // Wait for Watch B atlas + show, then expand to Menú B.
    let mut ms = 300_u64;
    let started = std::time::Instant::now();
    loop {
        let out = step(&mut menu, &make_frame(ms, None, 0.0));
        if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    ms += 1_000;
    let aim_capsule = aim_layer_px(
        watch::COLLAPSED_SHELL.x + 80.0,
        watch::COLLAPSED_SHELL.center().y,
    );
    step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
    ms += 60;
    for _ in 0..20 {
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        ms += 40;
    }

    // Open Notifications and verify Back returns to Bento grid cleanly.
    let notif_btn = if vision_watch::ENABLED {
        let r = watch_face::dashboard_buttons(false)
            .into_iter()
            .find(|(_, a)| *a == watch_face::WatchDashboardAction::OpenInbox)
            .unwrap()
            .0;
        aim_layer_px(
            watch::DASHBOARD_ORIGIN_PX.x + r.center().x,
            watch::DASHBOARD_ORIGIN_PX.y + r.center().y,
        )
    } else {
        aim_layer_px(
            watch::DASHBOARD_ORIGIN_PX.x + 398.0,
            watch::DASHBOARD_ORIGIN_PX.y + 312.0,
        )
    };
    step(&mut menu, &make_frame(ms, Some(notif_btn), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(notif_btn), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(notif_btn), 0.0));
    assert!(menu.watch.is_inbox_open());
    ms += 60;
    let close_inbox_btn = if vision_watch::ENABLED {
        let r = watch_face::dashboard_buttons(true)
            .into_iter()
            .find(|(_, a)| *a == watch_face::WatchDashboardAction::InboxBack)
            .unwrap()
            .0;
        aim_layer_px(
            watch::DASHBOARD_ORIGIN_PX.x + r.center().x,
            watch::DASHBOARD_ORIGIN_PX.y + r.center().y,
        )
    } else {
        notif_btn
    };
    step(&mut menu, &make_frame(ms, Some(close_inbox_btn), 0.9));
    step(&mut menu, &make_frame(ms + 20, Some(close_inbox_btn), 0.0));
    assert!(
        !menu.watch.is_inbox_open(),
        "closing Notifications must return to main controls"
    );
    ms += 40;
    step(&mut menu, &make_frame(ms, Some(notif_btn), 0.9));
    step(&mut menu, &make_frame(ms + 20, Some(notif_btn), 0.0));
    assert!(menu.watch.is_inbox_open());
    ms += 40;
    for _ in 0..16 {
        step(&mut menu, &make_frame(ms, Some(notif_btn), 0.0));
        ms += 40;
    }
    assert!(menu.watch.inbox_progress(ms as f64 / 1000.0) > 0.9);

    // Phone-style vertical drag scroll: drag UP scrolls list DOWN (`scroll > 0`).
    let list_r = watch_face::active_inbox_list_rect();
    let row_start_y = watch::DASHBOARD_ORIGIN_PX.y + list_r.y + 110.0;
    let row_x = watch::DASHBOARD_ORIGIN_PX.x + list_r.x + 140.0;
    step(
        &mut menu,
        &make_frame(ms, Some(aim_layer_px(row_x, row_start_y)), 0.0),
    );
    step(
        &mut menu,
        &make_frame(ms + 20, Some(aim_layer_px(row_x, row_start_y)), 0.9),
    );
    step(
        &mut menu,
        &make_frame(ms + 40, Some(aim_layer_px(row_x, row_start_y - 50.0)), 0.9),
    );
    step(
        &mut menu,
        &make_frame(ms + 60, Some(aim_layer_px(row_x, row_start_y - 50.0)), 0.0),
    );
    assert!(
        menu.watch_inbox_scroll > 30.0,
        "dragging laser up should scroll notifications down: {}",
        menu.watch_inbox_scroll
    );
    ms += 80;

    // Horizontal swipe right (`>= 105 px`) dismisses that individual notification.
    let before_count = ex.inbox().len();
    let top_row_y =
        watch::DASHBOARD_ORIGIN_PX.y + list_r.y + if vision_watch::ENABLED { 42.0 } else { 18.0 };
    let start_x = watch::DASHBOARD_ORIGIN_PX.x + list_r.x + 60.0;
    step(
        &mut menu,
        &make_frame(ms, Some(aim_layer_px(start_x, top_row_y)), 0.0),
    );
    step(
        &mut menu,
        &make_frame(ms + 20, Some(aim_layer_px(start_x, top_row_y)), 0.9),
    );
    step(
        &mut menu,
        &make_frame(ms + 40, Some(aim_layer_px(start_x + 135.0, top_row_y)), 0.9),
    );
    step(
        &mut menu,
        &make_frame(ms + 60, Some(aim_layer_px(start_x + 135.0, top_row_y)), 0.0),
    );
    assert_eq!(
        ex.inbox().len(),
        before_count - 1,
        "horizontal swipe >= 105px must dismiss a single notification"
    );
}

#[test]
fn watch_expanded_menu_b_auto_closes_after_three_seconds_without_laser() {
    let mut menu = overlay_right_watch(3.0);
    let position = [0.05, 1.32, -0.25];
    let eye = [0.0, 1.6, 0.0];
    let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
    let x = to_eye;
    let z = [1.0, 0.0, 0.0];
    let y = geometry::normalize(geometry::cross(z, x)).unwrap();
    let wrist_aim = RigidPose {
        position,
        orientation: geometry::from_axes(x, y, z),
    };
    let placed = menu
        .watch
        .place(
            wrist_aim,
            RigidPose {
                position: eye,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
    let right = ((watch::COLLAPSED_SHELL.x + 80.0) / watch::WATCH_SIZE_PX.0 as f32 - 0.5)
        * watch::WATCH_SIZE_M[0];
    let down = (watch::COLLAPSED_SHELL.center().y / watch::WATCH_SIZE_PX.1 as f32 - 0.5)
        * watch::WATCH_SIZE_M[1];
    let pt = offset_pose(placed.layer_pose, right, down).position;
    let aim_capsule = RigidPose {
        position: geometry::add(pt, geometry::scale(normal, 0.3)),
        orientation: placed.layer_pose.orientation,
    };
    let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
        let mut f = input(ms, 0, 0.0);
        f.goo_available = true;
        f.head = Some(head);
        f.aim[RIGHT] = Some(wrist_aim);
        f.aim[LEFT] = aim;
        f.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger,
            ..ControllerInputSnapshot::ZERO
        });
        f
    };

    let mut ms = 300_u64;
    let started = std::time::Instant::now();
    loop {
        let out = step(&mut menu, &make_frame(ms, None, 0.0));
        if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    ms += 1_000;
    step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
    assert!(menu.watch.is_expanded());

    // Still expanded at 2.5s without laser, then closes automatically at 3.05s.
    ms += 100;
    step(&mut menu, &make_frame(ms, None, 0.0));
    ms += 2_500;
    step(&mut menu, &make_frame(ms, None, 0.0));
    assert!(menu.watch.is_expanded());
    ms += 550;
    step(&mut menu, &make_frame(ms, None, 0.0));
    assert!(
        !menu.watch.is_expanded(),
        "expanded Menú B must close back to Watch B after 3.0s without laser aim"
    );
}

#[test]
fn the_scene_fills_the_empty_view_until_the_game_arrives() {
    let mut menu = overlay(3.0);
    menu.pc_content(snail_openxr_client::PcContent::Nothing);
    let mut covered = None;
    for ms in (0..60_000).step_by(100) {
        let out = step(&mut menu, &input(ms, 0, 0.0));
        if out.sky.as_ref().is_some_and(|sky| sky.hide_projection) {
            covered = out.sky;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let sky = covered.expect("the backdrop covers the empty view once painted");
    assert_eq!(sky.opacity, 1.0);
    // The capsule stands round the eyes: windows and floor at least.
    assert!(sky.scenery.len() >= 2, "{:?}", sky.scenery.len());
    assert!(sky
        .scenery
        .iter()
        .all(|layer| layer.image < sky.scenery_images.len()));
    assert!(
        !menu.zen.is_active(),
        "a backdrop is not zen: no sound, no rest"
    );

    // The game comes: the scene gives way within a moment.
    menu.pc_content(snail_openxr_client::PcContent::Game);
    let mut ms = 70_000;
    let mut gone = false;
    for _ in 0..20 {
        ms += 50;
        if step(&mut menu, &input(ms, 0, 0.0)).sky.is_none() {
            gone = true;
            break;
        }
    }
    assert!(gone, "the backdrop leaves when the game is shown");
}

#[test]
fn zen_bubble_enters_a_sky_and_desktop_mode_ending_leaves_it() {
    let mut menu = overlay(3.0);
    let base = input(0, 0, 0.0);
    let mut ready = OverlayFrameOutput::default();
    menu.set_desktop_mode(true, &base, &mut ready);
    assert!(menu.desktop_mode && menu.vr_desktop_open);
    let (pose, _) = zen::bubble_beside(menu.vr_desktop_shape());
    let normal = geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]);
    let aim = RigidPose {
        position: geometry::add(pose.position, geometry::scale(normal, 0.5)),
        orientation: pose.orientation,
    };
    let frame_at = |ms: u64, trigger: f32| {
        let mut frame = input(ms, 0, trigger);
        frame.aim[RIGHT] = Some(aim);
        frame.inputs[RIGHT] = Some(ControllerInputSnapshot {
            trigger,
            ..ControllerInputSnapshot::ZERO
        });
        frame
    };

    let seen = step(&mut menu, &frame_at(100, 0.0));
    assert!(layers(&seen).contains(&ZEN_BUBBLE), "{:?}", layers(&seen));
    assert!(!menu.zen.is_active());
    // The laser on the bubble blocks the game's hand; a pull enters zen.
    step(&mut menu, &frame_at(160, 0.9));
    assert!(menu.zen.is_entered());

    // The renderer paints the sky; once there it is asked for.
    let mut sky = None;
    for ms in (220..60_000).step_by(100) {
        let out = step(&mut menu, &frame_at(ms, 0.0));
        if out.sky.is_some() {
            sky = out.sky;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let sky = sky.expect("the sky layer is requested once painted");
    assert!(sky.opacity > 0.0);
    assert!(sky.cube.is_valid());

    // Desktop mode ending (screen closed) takes the user out of zen.
    let mut out = OverlayFrameOutput::default();
    menu.set_desktop_mode(false, &base, &mut out);
    step(&mut menu, &input(70_000, 0, 0.0));
    assert!(!menu.zen.is_entered());
}

#[test]
fn the_room_scene_asks_for_passthrough_and_paints_nothing() {
    let mut menu = overlay(3.0);
    menu.zen = zen::Zen::new(crate::settings::ZenScene::RealRoom, true);
    menu.passthrough_available(true, true);
    let base = input(0, 0, 0.0);
    let mut ready = OverlayFrameOutput::default();
    menu.set_desktop_mode(true, &base, &mut ready);
    menu.zen.enter();

    let mut seen = OverlayFrameOutput::default();
    for ms in (60..2400).step_by(60) {
        seen = step(&mut menu, &input(ms, 0, 0.0));
    }
    assert!(seen.sky.is_none());
    let room = seen.passthrough.expect("the room is asked for");
    assert!(room.opacity > 0.99 && room.hide_projection, "{room:?}");
}

#[test]
fn without_passthrough_a_saved_room_scene_becomes_the_sky() {
    let mut menu = overlay(3.0);
    menu.zen = zen::Zen::new(crate::settings::ZenScene::RealRoom, true);
    menu.passthrough_available(false, false);
    assert_eq!(menu.zen.scene(), crate::settings::ZenScene::PaintedSky);
}

#[test]
fn disabling_zen_mode_blocks_single_right_stick_tap_from_entering_zen_or_desktop_mode() {
    let mut menu = overlay(3.0);
    menu.zen_enabled = false;
    assert!(!menu.desktop_mode);
    assert!(!menu.zen_bubble_visible());

    // Simulate a single short right-stick tap (press then release within tap window).
    let tap_down = input(100, touch_plus_buttons::THUMBSTICK_CLICK as u16, 0.0);
    let mut tap_down_right = tap_down;
    tap_down_right.inputs[RIGHT] = Some(ControllerInputSnapshot {
        buttons_pressed: touch_plus_buttons::THUMBSTICK_CLICK as u16,
        ..ControllerInputSnapshot::ZERO
    });
    tap_down_right.inputs[LEFT] = None;
    step(&mut menu, &tap_down_right);

    let mut tap_up_right = input(180, 0, 0.0);
    tap_up_right.inputs[RIGHT] = Some(ControllerInputSnapshot::ZERO);
    tap_up_right.inputs[LEFT] = None;
    step(&mut menu, &tap_up_right);

    assert!(
        !menu.desktop_mode,
        "single stick tap must not enter desktop/zen mode when Zen mode is disabled"
    );
    assert!(!menu.zen.is_active());
    assert!(!menu.zen_bubble_visible());
}

#[test]
fn subrect_blur_quad_maps_pixel_rects_and_respects_glass_blur_flag() {
    let q = MenuOverlay::subrect_blur_quad(
        RigidPose::IDENTITY,
        [1.0, 0.5],
        (1000, 500),
        Rect::new(0.0, 0.0, 500.0, 250.0),
        21.5,
    );
    assert!((q.pose.position[0] + 0.25).abs() < 1e-5);
    assert!((q.pose.position[1] - 0.125).abs() < 1e-5);
    assert!((q.size[0] - 0.497).abs() < 1e-4);
    assert!((q.size[1] - 0.247).abs() < 1e-4);
    assert!((q.corner_radius_m - 0.020).abs() < 1e-4);

    let mut menu = overlay(3.0);
    menu.glass_blur_setting = false;
    menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
    let sourced = |ms| OverlayFrameInput {
        glass_blur_source: true,
        android_gamepad: None,
        ..input(ms, 0, 0.0)
    };
    let off = step(&mut menu, &sourced(16));
    assert!(off.glass_blur_quads.is_empty());

    menu.glass_blur_setting = true;
    step(&mut menu, &sourced(32));
    let on = step(&mut menu, &sourced(400));
    assert!(menu.glass_blur);
    assert!(!on.glass_blur_quads.is_empty());
    assert!(on.glass_blur_quads.len() <= MAX_GLASS_BLUR_QUADS);
}

#[test]
fn glass_falls_back_to_solid_without_a_blur_source() {
    let mut menu = overlay(3.0);
    menu.glass_blur_setting = true;
    menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
    let sourced = |ms, source| OverlayFrameInput {
        glass_blur_source: source,
        android_gamepad: None,
        ..input(ms, 0, 0.0)
    };
    // Starts solid and waits a moment for the source to settle.
    step(&mut menu, &sourced(16, true));
    assert!(!menu.glass_blur);
    let on = step(&mut menu, &sourced(400, true));
    assert!(menu.glass_blur);
    assert!(!on.glass_blur_quads.is_empty());
    // A short gap (late stream frame) keeps the glass look.
    step(&mut menu, &sourced(500, false));
    step(&mut menu, &sourced(700, false));
    assert!(menu.glass_blur);
    // A lasting gap drops to solid and stops asking for blur.
    let off = step(&mut menu, &sourced(1100, false));
    assert!(!menu.glass_blur);
    assert!(off.glass_blur_quads.is_empty());
}

#[test]
fn settings_panel_materializes_and_fades_out_interruptibly_when_opacity_supported() {
    let mut menu = overlay(3.0);
    let mut f_open = input(0, 0, 0.0);
    f_open.opacity_available = true;
    menu.open(&f_open, &mut OverlayFrameOutput::default());

    let mut f1 = input(40, 0, 0.0);
    f1.opacity_available = true;
    let q1 = step(&mut menu, &f1)
        .quads
        .into_iter()
        .find(|q| q.layer == PANEL)
        .unwrap();
    assert!(q1.opacity > 0.1 && q1.opacity < 0.99, "{q1:?}");
    assert!(q1.size[0] < arpa::stage::PANEL_M[0] && q1.size[0] >= arpa::stage::PANEL_M[0] * 0.95);

    let mut f2 = input(600, 0, 0.0);
    f2.opacity_available = true;
    let q2 = step(&mut menu, &f2)
        .quads
        .into_iter()
        .find(|q| q.layer == PANEL)
        .unwrap();
    assert_eq!(q2.opacity, 1.0);
    assert_eq!(q2.size, arpa::stage::PANEL_M);

    // Closing emits a smooth brief fade-out while immediately releasing inputs.
    menu.close(&mut OverlayFrameOutput::default());
    let mut f3 = input(640, 0, 0.8);
    f3.opacity_available = true;
    let out3 = step(&mut menu, &f3);
    let q3 = out3.quads.iter().find(|q| q.layer == PANEL).unwrap();
    assert!(q3.opacity > 0.05 && q3.opacity < 0.95, "{q3:?}");
    assert_eq!(out3.forwarded_inputs[1].unwrap().trigger, 0.8);

    // Mid-close reopen picks up cleanly from the current fade value without jumping to 0.
    menu.open(&f3, &mut OverlayFrameOutput::default());
    let mut f4 = input(656, 0, 0.0);
    f4.opacity_available = true;
    let q4 = step(&mut menu, &f4)
        .quads
        .into_iter()
        .find(|q| q.layer == PANEL)
        .unwrap();
    assert!(q4.opacity >= q3.opacity * 0.95, "{q3:?} vs {q4:?}");
}

#[test]
fn control_center_passthrough_horizontal_slider_toggles_and_drags_mix() {
    let mut menu = overlay_right_watch(3.0);
    menu.passthrough_available(true, false);

    let wrist_aim = RigidPose {
        position: [0.05, 1.22, -0.25],
        orientation: {
            let to_eye =
                geometry::normalize(geometry::sub([0.0, 1.6, 0.0], [0.05, 1.22, -0.25])).unwrap();
            let z = [1.0, 0.0, 0.0];
            let y = geometry::normalize(geometry::cross(z, to_eye)).unwrap();
            geometry::from_axes(to_eye, y, z)
        },
    };
    let eye = [0.0, 1.6, 0.0];
    let placed = menu
        .watch
        .place(
            wrist_aim,
            RigidPose {
                position: eye,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
    let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
    let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
    let head = RigidPose {
        position: eye,
        orientation: geometry::from_axes(side, geometry::cross(back, side), back),
    };
    let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
    let aim_layer_px = |px: f32, py: f32| {
        let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
        let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
        let pt = offset_pose(placed.layer_pose, right, down).position;
        RigidPose {
            position: geometry::add(pt, geometry::scale(normal, 0.3)),
            orientation: placed.layer_pose.orientation,
        }
    };
    let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
        let mut f = input(ms, 0, 0.0);
        f.goo_available = true;
        f.head = Some(head);
        f.aim[RIGHT] = Some(wrist_aim);
        f.aim[LEFT] = aim;
        f.inputs[LEFT] = Some(ControllerInputSnapshot {
            trigger,
            ..ControllerInputSnapshot::ZERO
        });
        f
    };

    let mut ms = 300_u64;
    let started = std::time::Instant::now();
    loop {
        let out = step(&mut menu, &make_frame(ms, None, 0.0));
        if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        ms += 10;
    }
    ms += 1_000;

    // Open Control Center.
    let aim_capsule = aim_layer_px(
        watch::COLLAPSED_SHELL.x + 80.0,
        watch::COLLAPSED_SHELL.center().y,
    );
    step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
    ms += 80;
    for _ in 0..20 {
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        ms += 40;
    }
    assert!(menu.watch.is_expanded());

    let room = vision_watch::room_rect(false);
    let ry = watch::DASHBOARD_ORIGIN_PX.y + room.center().y;
    let toggle_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.x + 22.0, ry);
    // Quick tap on left icon toggles ON without modifying mix_percent.
    assert!(!menu.room_mix.is_on());
    step(&mut menu, &make_frame(ms, Some(toggle_aim), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(toggle_aim), 0.9));
    step(&mut menu, &make_frame(ms + 40, Some(toggle_aim), 0.0));
    assert!(menu.room_mix.is_on());
    ms += 60;

    // Quick tap again toggles OFF.
    step(&mut menu, &make_frame(ms, Some(toggle_aim), 0.9));
    step(&mut menu, &make_frame(ms + 20, Some(toggle_aim), 0.0));
    assert!(!menu.room_mix.is_on());
    ms += 60;

    // Press and drag along the horizontal track turns passthrough ON and sets mix_percent.
    let mid_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.center().x, ry);
    let high_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.right() - 20.0, ry);
    step(&mut menu, &make_frame(ms, Some(mid_aim), 0.0));
    step(&mut menu, &make_frame(ms + 20, Some(mid_aim), 0.9));
    assert!(menu.room_mix.is_on());
    step(&mut menu, &make_frame(ms + 40, Some(high_aim), 0.9));
    assert!(
        menu.passthrough.mix_percent >= 80,
        "{}",
        menu.passthrough.mix_percent
    );

    // Dragging all the way to the left edge turns passthrough OFF while preserving valid mix_percent >= MIN_MIX.
    let zero_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.x + 6.0, ry);
    step(&mut menu, &make_frame(ms + 60, Some(zero_aim), 0.9));
    step(&mut menu, &make_frame(ms + 80, Some(zero_aim), 0.0));
    assert!(!menu.room_mix.is_on());
    assert!(menu.passthrough.mix_percent >= crate::settings::PassthroughSettings::MIN_MIX);
}

#[test]
fn menu_haptics_off_mutes_ui_haptics() {
    let settings = QuestSettings {
        menu_haptics: false,
        ..Default::default()
    };
    let menu = MenuOverlay::new(MenuSetup {
        settings,
        settings_dir: None,
        links: None,
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    let mut out = OverlayFrameOutput::default();
    menu.emit_haptic(&mut out, ControllerId::RIGHT, 0.25, 12);
    assert!(out.haptics.is_empty());

    let on_settings = QuestSettings {
        menu_haptics: true,
        ..Default::default()
    };
    let menu_on = MenuOverlay::new(MenuSetup {
        settings: on_settings,
        settings_dir: None,
        links: None,
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    menu_on.emit_haptic(&mut out, ControllerId::LEFT, 0.09, 5);
    assert_eq!(out.haptics.len(), 1);
    assert_eq!(out.haptics[0].controller_id, ControllerId::LEFT);
}

#[test]
fn watch_sleep_toggle_updates_immediately_before_phase_event() {
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
        settings_dir: None,
        links: None,
        open_at_start: false,
        battery: None,
    })
    .unwrap();
    assert!(!menu.sleep_active_effective(1.0));
    // Simulate clicking ToggleSleep: optimistic state flips immediately to active.
    let next = !menu.sleep_active_effective(1.0);
    menu.sleep_optimistic = Some((next, 1.0 + 1.5));
    assert!(menu.sleep_active_effective(1.05));
    assert_eq!(menu.sleep_phase, snail_sleep::SleepPhase::Awake);
    // Once FadingIn arrives, it confirms the optimistic active state and clears override.
    menu.sleep_phase = snail_sleep::SleepPhase::FadingIn;
    if menu
        .sleep_optimistic
        .is_some_and(|(opt, _)| opt == MenuOverlay::sleep_phase_active(menu.sleep_phase))
    {
        menu.sleep_optimistic = None;
    }
    assert!(menu.sleep_optimistic.is_none());
    assert!(menu.sleep_active_effective(1.1));
    // Deactivating flips to false immediately even while still Asleep.
    menu.sleep_phase = snail_sleep::SleepPhase::Asleep;
    let next_off = !menu.sleep_active_effective(2.0);
    menu.sleep_optimistic = Some((next_off, 2.0 + 1.5));
    assert!(!menu.sleep_active_effective(2.05));
    // Awake clears the override.
    menu.sleep_phase = snail_sleep::SleepPhase::Awake;
    if menu
        .sleep_optimistic
        .is_some_and(|(opt, _)| opt == MenuOverlay::sleep_phase_active(menu.sleep_phase))
    {
        menu.sleep_optimistic = None;
    }
    assert!(menu.sleep_optimistic.is_none());
    assert!(!menu.sleep_active_effective(2.1));
}

#[test]
fn toast_notification_stays_anchored_in_world_space_when_head_tilts() {
    let mut menu = overlay(3.0);
    let overlay_ex = crate::overlay_ex::OverlayExHandle::default();
    menu.overlay_ex = Some(overlay_ex.clone());
    let make_frame = |ms: u64, head_ori: [f32; 4]| {
        let mut f = input(ms, 0, 0.0);
        f.head = Some(RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: head_ori,
        });
        f
    };

    overlay_ex.push_notification(crate::overlay_ex::VrNotificationItem {
        id: 1,
        app_name: "Discord".to_owned(),
        title: "Test".to_owned(),
        body: "Anchored".to_owned(),
        timeout_ms: 4000,
        urgency: 1,
        received_at: std::time::Instant::now(),
    });
    // First frame starts toast fade-in (opacity = 0.0); advance past start so it is visible.
    let _ = step(&mut menu, &make_frame(500, [0.0, 0.0, 0.0, 1.0]));
    let out1 = step(&mut menu, &make_frame(620, [0.0, 0.0, 0.0, 1.0]));
    let q1 = out1
        .foreground_quads
        .iter()
        .find(|q| q.layer == TOAST)
        .expect("toast quad visible");

    // Roll head ~30 degrees right and turn yaw ~45 degrees; toast must stay fixed in world space.
    let tilted = geometry::normalize_quat(geometry::mul_quat(
        geometry::yaw_rotation(-0.78),
        geometry::roll_rotation(-0.52),
    ));
    let out2 = step(&mut menu, &make_frame(900, tilted));
    let q2 = out2
        .foreground_quads
        .iter()
        .find(|q| q.layer == TOAST)
        .expect("toast quad still visible");
    for i in 0..4 {
        assert!(
            (q1.pose.orientation[i] - q2.pose.orientation[i]).abs() < 1e-5,
            "toast orientation must stay fixed when head tilts: {:?} vs {:?}",
            q1.pose.orientation,
            q2.pose.orientation
        );
    }
    assert!(
        (q1.pose.position[0] - q2.pose.position[0]).abs() < 1e-5
            && (q1.pose.position[2] - q2.pose.position[2]).abs() < 1e-5,
        "toast XZ position must stay fixed when head tilts: {:?} vs {:?}",
        q1.pose.position,
        q2.pose.position
    );
}

#[test]
fn keyboard_compact_and_full_layouts_match_redesign() {
    let compact = keyboard::build_layout_for(false);
    // Compact has inline Hide (X) instead of Esc at bottom-right.
    assert!(compact.iter().any(|k| k.kind == keyboard::KeyKind::Hide));
    assert!(!compact
        .iter()
        .any(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_ESC)));
    // Compact replaces right Alt/Ctrl with Left/Right arrow keys between Space and < >.
    assert!(!compact.iter().any(|k| matches!(
        k.kind,
        keyboard::KeyKind::StickyModifier {
            code: keyboard::KEY_RIGHTALT,
            ..
        }
    )));
    assert!(!compact.iter().any(|k| matches!(
        k.kind,
        keyboard::KeyKind::StickyModifier {
            code: keyboard::KEY_RIGHTCTRL,
            ..
        }
    )));
    let c_space = compact
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_SPACE))
        .unwrap();
    let c_left = compact
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_LEFT))
        .unwrap();
    let c_right = compact
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_RIGHT))
        .unwrap();
    let c_iso = compact
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_102ND))
        .unwrap();
    assert!((c_space.rect.y - c_left.rect.y).abs() < 1.0);
    assert!((c_left.rect.y - c_right.rect.y).abs() < 1.0);
    assert!((c_right.rect.y - c_iso.rect.y).abs() < 1.0);
    assert!(
        c_space.rect.x < c_left.rect.x
            && c_left.rect.x < c_right.rect.x
            && c_right.rect.x < c_iso.rect.x
    );
    assert_eq!(
        keyboard::effective_key_kind(c_iso, false, crate::settings::KeyboardLayout::En),
        keyboard::KeyKind::StickyModifier {
            code: keyboard::KEY_RIGHTALT,
            mask: keyboard::MOD_ALT,
        }
    );
    assert_eq!(
        keyboard::effective_key_kind(c_iso, false, crate::settings::KeyboardLayout::Es),
        keyboard::KeyKind::Normal(keyboard::KEY_102ND)
    );
    assert_eq!(
        keyboard::effective_key_kind(c_iso, false, crate::settings::KeyboardLayout::Latam),
        keyboard::KeyKind::Normal(keyboard::KEY_102ND)
    );
    assert_eq!(
        keyboard::effective_key_kind(c_iso, true, crate::settings::KeyboardLayout::En),
        keyboard::KeyKind::Normal(keyboard::KEY_102ND)
    );
    // No bottom chrome hide button remains in top_bar_buttons.
    assert!(keyboard::top_bar_buttons(keyboard::KeyboardMode::Pc).len() == 5);

    let full = keyboard::build_layout_for(true);
    let count_code = |code: u16| {
        full.iter()
            .filter(|k| k.kind == keyboard::KeyKind::Normal(code))
            .count()
    };
    assert_eq!(count_code(keyboard::KEY_DELETE), 1, "no duplicate Del");
    assert_eq!(count_code(keyboard::KEY_F13), 1);
    assert_eq!(count_code(keyboard::KEY_F14), 1);
    assert_eq!(count_code(keyboard::KEY_SYSRQ), 1);
    assert_eq!(count_code(keyboard::KEY_INSERT), 1);
    assert_eq!(
        full.iter()
            .filter(|k| k.kind == keyboard::KeyKind::Hide)
            .count(),
        1
    );

    let f13 = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_F13))
        .unwrap();
    let f14 = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_F14))
        .unwrap();
    let prt = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_SYSRQ))
        .unwrap();
    assert!((f13.rect.y - f14.rect.y).abs() < 1.0 && (f14.rect.y - prt.rect.y).abs() < 1.0);
    assert!(f13.rect.x < f14.rect.x && f14.rect.x < prt.rect.x);

    let ins = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_INSERT))
        .unwrap();
    let end = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_END))
        .unwrap();
    let pgdn = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_PAGEDOWN))
        .unwrap();
    assert!((ins.rect.y - end.rect.y).abs() < 1.0 && (end.rect.y - pgdn.rect.y).abs() < 1.0);
    assert!(ins.rect.x < end.rect.x && end.rect.x < pgdn.rect.x);

    let iso = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Normal(keyboard::KEY_102ND))
        .unwrap();
    let hide = full
        .iter()
        .find(|k| k.kind == keyboard::KeyKind::Hide)
        .unwrap();
    assert!((iso.rect.y - hide.rect.y).abs() < 1.0);
    assert!(iso.rect.x < hide.rect.x);
}

#[test]
fn the_game_launcher_comes_up_over_the_desktop_and_opens_a_game() {
    use snail_protocol::{GameAction, GameEntry, GameLaunchState, GameList, Sequence, MAX_GAMES};
    let desktop = DesktopHandle::default();
    desktop.begin_session(true);
    desktop.set_pointer_available(true);
    let mut menu = MenuOverlay::new(MenuSetup {
        settings: QuestSettings::default(),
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
    let mut ms = 0;
    let mut frame = |menu: &mut MenuOverlay, aim: Option<geometry::Vec3>, trigger: f32| {
        ms += 14;
        let mut frame = input(ms, 0, trigger);
        frame.desktop_shape = Some(DesktopShape::Quad {
            pose: RigidPose {
                position: [0.0, 1.6, -2.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [2.4, 1.35],
        });
        // From the head to `aim`, or off to the side.
        let to = aim.unwrap_or([-9.0, 9.0, -1.0]);
        let mut pose = geometry::billboard([0.0, 1.6, 0.0], to).unwrap();
        let turn = geometry::yaw_rotation(std::f32::consts::PI);
        pose.orientation = geometry::mul_quat(pose.orientation, turn);
        frame.aim[RIGHT] = Some(pose);
        step(menu, &frame)
    };
    let list = |vr_active: bool| {
        let mut entries = [GameEntry::default(); MAX_GAMES];
        entries[0] = GameEntry {
            app_id: 438_100,
            icon: 0,
            minutes_ago: 5,
            name: "VRChat",
        };
        GameList {
            sequence: Sequence::new(1),
            vr_active,
            count: 1,
            entries,
        }
    };
    let panel = |output: &OverlayFrameOutput| {
        let quads = &output.quads;
        quads.iter().find(|quad| quad.layer == GAMES).copied()
    };
    for _ in 0..20 {
        assert!(panel(&frame(&mut menu, None, 0.0)).is_none());
    }

    let games = desktop.games().clone();
    games.begin_session(true);
    games.set_list(&list(false));
    // The picture is painted on its own thread.
    let mut shown = None;
    for _ in 0..400 {
        shown = panel(&frame(&mut menu, None, 0.0));
        if shown.is_some_and(|quad| quad.opacity == 1.0) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let quad = shown.expect("comes up");
    let image = menu.latest_image(GAMES, 0).unwrap();
    assert!(image.matches(menu.layer_specs()[GAMES]));

    // The icon is near the left end, the × at the right end.
    let along = |x: f32| {
        let local = [x * quad.size[0], 0.0, 0.0];
        geometry::add(
            quad.pose.position,
            geometry::rotate(quad.pose.orientation, local),
        )
    };
    let (icon, close) = (along(-0.35), along(0.42));
    while desktop.take_pointer_motion().is_some() {}
    let pointing = frame(&mut menu, Some(icon), 0.0);
    assert!(layers(&pointing).contains(&CURSOR));
    let at = |layer: usize| layers(&pointing).iter().position(|l| *l == layer);
    assert!(at(GAMES) < at(BEAM), "the laser is drawn over it");
    let pressed = frame(&mut menu, Some(icon), 1.0);
    assert!(!pressed.haptics.is_empty());
    assert_eq!(games.take_request(), Some(GameAction::Launch(438_100)));
    assert_eq!(games.view().launch, GameLaunchState::Opening(438_100));
    assert!(desktop.take_pointer_motion().is_none(), "the mouse stays");
    // The smoothed laser takes a moment to get to the ×.
    for _ in 0..30 {
        frame(&mut menu, Some(close), 0.0);
    }

    // Closed with the trigger still down: the screen behind gets no click.
    frame(&mut menu, Some(close), 1.0);
    for _ in 0..30 {
        frame(&mut menu, Some(close), 1.0);
    }
    assert!(panel(&frame(&mut menu, Some(close), 1.0)).is_none());
    assert!(desktop.take_pointer_button().is_none());
    frame(&mut menu, Some(close), 0.0);
    frame(&mut menu, Some(close), 1.0);
    for _ in 0..30 {
        frame(&mut menu, Some(close), 1.0);
    }
    assert!(desktop.take_pointer_button().is_some(), "the next one does");

    // The game opens and closes: it does not come back.
    for vr_active in [true, false] {
        games.set_list(&list(vr_active));
        for _ in 0..40 {
            assert!(panel(&frame(&mut menu, None, 0.0)).is_none());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// Everything outside the panel that has texts of its own: the watch, the toolbar of the desktop,
/// the keyboard, the last games and the warnings. What English also cuts is a name of the PC, not a text.
#[test]
fn watch_toolbar_and_keyboard_cut_no_text_in_any_language() {
    use super::desktop_toolbar::{self, ToolbarState};
    use super::game_launcher::{Face, FaceState, IconCache};
    use super::keyboard::{
        KeyboardBubblePainter, KeyboardBubbleVisualState, KeyboardMode, KeyboardPainter,
        KeyboardVisualState, KEYBOARD_BUBBLE_MORPH_STEPS,
    };
    use super::watch_face::{FaceContent, RoomBadge};
    use crate::overlay_ex::VrNotificationItem;
    use snail_protocol::GameLaunchFailure;
    use snail_ui::{take_cut_texts, Appearance, Fonts, Language, TextId};

    let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
    let mut keyboard = KeyboardPainter::new(Appearance::Nacar).unwrap();
    let mut bubble = KeyboardBubblePainter::new(Appearance::Nacar);
    let mut icons = IconCache::default();
    let mut cuts_in = |language: Language| {
        fonts.set_language(language);
        take_cut_texts();
        let notice = VrNotificationItem {
            id: 1,
            timeout_ms: 4000,
            urgency: 1,
            app_name: "SnailXR".to_owned(),
            title: TextId::GamepadModeOnTitle.text(language).to_owned(),
            body: TextId::GamepadModeOnBody.text(language).to_owned(),
            received_at: std::time::Instant::now(),
        };
        let open = FaceContent {
            expanded: true,
            language,
            mic_enabled: Some(true),
            host_name: Some("PC".to_owned()),
            latency_ms: Some(38),
            room: Some(RoomBadge {
                on: true,
                mix_percent: 35,
                window: false,
            }),
            ..FaceContent::sample()
        };
        for on in [false, true] {
            for content in [
                FaceContent {
                    expanded: false,
                    perf_pinned: on,
                    ..open.clone()
                },
                FaceContent {
                    mic_enabled: Some(on),
                    desktop_open: on,
                    keyboard_open: on,
                    sleep_active: on,
                    share_vrc_confirmed: on,
                    ..open.clone()
                },
                FaceContent {
                    room: Some(RoomBadge {
                        on,
                        mix_percent: 100,
                        window: true,
                    }),
                    inbox_open: true,
                    unread_notifications: usize::from(on),
                    inbox: vec![notice.clone(); usize::from(on)],
                    ..open.clone()
                },
                FaceContent {
                    perf_open: true,
                    perf_pinned: on,
                    host_name: None,
                    latency_ms: None,
                    ..open.clone()
                },
            ] {
                super::vision_watch::paint(&mut fonts, &content);
            }
            let bar = ToolbarState {
                monitors: vec![(1, "DP-1".into()), (2, "DP-2".into())],
                active_source: Some(1),
                keyboard_visible: on,
                gamepad_available: true,
                gamepad_mode: on,
                rotating: on,
                locked: on,
                curved: on,
                loading: on,
                language,
                ..ToolbarState::default()
            };
            desktop_toolbar::paint_atlas(&mut fonts, &bar.atlas_state());
            desktop_toolbar::paint(&mut fonts, &bar);
            for mode in [KeyboardMode::Pc, KeyboardMode::VrcChat] {
                keyboard.paint(KeyboardVisualState {
                    mode,
                    full_layout: on,
                    language,
                    ..KeyboardVisualState::default()
                });
            }
        }
        bubble.paint(
            &mut fonts,
            KeyboardBubbleVisualState {
                hovered: true,
                morph_step: KEYBOARD_BUBBLE_MORPH_STEPS,
                language,
                glass_blur: false,
            },
        );
        super::toast::paint_vision(&mut fonts, &notice, false, language);
        let game = crate::games::Game {
            app_id: 1,
            name: "VRChat".to_owned(),
            minutes_ago: 0,
            icon_hash: 0,
            icon: None,
        };
        let failures = [
            GameLaunchFailure::NotInVr,
            GameLaunchFailure::Steam,
            GameLaunchFailure::OtherGame,
            GameLaunchFailure::NotListed,
        ];
        let states = failures.map(|reason| FaceState::Failed(0, reason));
        for state in states
            .into_iter()
            .chain([FaceState::Idle, FaceState::Opening(0)])
        {
            for (minutes_ago, closes_in) in [(0, None), (1440, None), (57_600, None), (0, Some(9))]
            {
                let face = Face {
                    games: vec![crate::games::Game {
                        minutes_ago,
                        ..game.clone()
                    }],
                    state,
                    hovered: None,
                    captioned: 0,
                    closes_in,
                    glass_blur: false,
                    language,
                };
                super::game_launcher::paint(&mut fonts, &mut icons, &face);
            }
        }
        take_cut_texts()
    };
    let names = cuts_in(Language::English);
    let mut cut = Vec::new();
    for language in Language::ALL {
        for text in cuts_in(language) {
            if !names.contains(&text) {
                cut.push(format!("{language:?} «{text}»"));
            }
        }
    }
    cut.dedup();
    assert!(cut.is_empty(), "{}: {}", names.len(), cut.join("\n"));
}

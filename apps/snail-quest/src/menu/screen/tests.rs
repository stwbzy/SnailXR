use std::net::SocketAddr;
use std::time::Instant;

use snail_openxr_client::DisplayRefresh;
use snail_protocol::{ProtocolVersion, ProtocolWindow, SettingDescriptor};
use snail_ui::{canvas_hash, Appearance, Panel, Point, PointerInput, Theme, SLIDER_READOUT};

use super::*;
use crate::discovery::DiscoveredServer;
use crate::pairing::PairingView;
use crate::remote_settings::{RemoteSettings, RemoteSnapshot};
use crate::settings::ServerEndpoints;

fn connection(phase: ConnectionPhase) -> ConnectionStatus {
    ConnectionStatus {
        phase,
        server: Some("192.168.1.20:39451".parse::<SocketAddr>().unwrap()),
        attempt: 1,
        negotiated: None,
        compatibility_mode: false,
        issue: None,
    }
}

fn model(status: MenuStatus) -> MenuModel {
    MenuModel {
        status,
        ..MenuModel::default()
    }
}

fn tab_index(tab: Tab) -> usize {
    Tab::ALL.iter().position(|t| *t == tab).unwrap()
}

fn frame(panel: &mut Panel, model: &mut MenuModel, input: PointerInput) -> ScreenActions {
    let mut actions = ScreenActions::default();
    panel.frame(input, |ui| build(ui, model, &mut actions));
    actions
}

/// Press and release at `point`; returns the merged actions.
fn click(panel: &mut Panel, model: &mut MenuModel, point: Point) -> ScreenActions {
    let mut merged = ScreenActions::default();
    for primary in [true, false] {
        let actions = frame(
            panel,
            model,
            PointerInput {
                position: Some(point),
                primary,
                scroll: 0.0,
            },
        );
        merged.close |= actions.close;
        merged.language_changed |= actions.language_changed;
        merged.hold_changed |= actions.hold_changed;
        merged.appearance_changed |= actions.appearance_changed;
        merged.watch_changed |= actions.watch_changed;
        merged.motion_changed |= actions.motion_changed;
        merged.brightness_changed |= actions.brightness_changed;
        merged.connect = merged.connect.or(actions.connect);
        merged.disconnect |= actions.disconnect;
        merged.autoconnect_changed |= actions.autoconnect_changed;
        merged.refresh_hz = merged.refresh_hz.or(actions.refresh_hz);
        merged.optics_changed |= actions.optics_changed;
        merged.tab_changed |= actions.tab_changed;
        merged.desktop_source = merged.desktop_source.or(actions.desktop_source);
        merged.desktop_layout_changed |= actions.desktop_layout_changed;
        merged.compositor_changed |= actions.compositor_changed;
        merged.desktop_recenter |= actions.desktop_recenter;
        merged.toggle_vr_desktop |= actions.toggle_vr_desktop;
        merged.body_calibrate |= actions.body_calibrate;
        merged.body_cancel |= actions.body_cancel;
        merged.body_request = merged.body_request.or(actions.body_request);
        merged.toggle_keyboard |= actions.toggle_keyboard;
        merged.pairing = merged.pairing.or(actions.pairing);
    }
    merged
}

/// Clicks over a grid inside `area` until `done` holds.
fn click_until(
    panel: &mut Panel,
    model: &mut MenuModel,
    area: Rect,
    mut done: impl FnMut(&MenuModel, &ScreenActions) -> bool,
) -> ScreenActions {
    let mut y = area.y;
    while y < area.bottom() {
        let mut x = area.x;
        while x < area.right() {
            let actions = click(panel, model, Point::new(x, y));
            if done(model, &actions) {
                return actions;
            }
            x += 24.0;
        }
        y += 12.0;
    }
    panic!("nothing in {area:?} did it");
}

// Content area of a 1280×800 panel with the default theme.
const CONTENT: Rect = Rect {
    x: 24.0 + SIDEBAR + 24.0,
    y: 24.0 + HEADER + 24.0,
    w: 1280.0 - 48.0 - SIDEBAR - 24.0,
    h: 800.0 - 48.0 - HEADER - 24.0 - FOOTER - 12.0,
};

fn panel() -> Panel {
    Panel::new(1280, 800, Theme::default()).unwrap()
}

#[test]
fn failing_connections_explain_why() {
    let mut status = connection(ConnectionPhase::Retrying);
    status.issue = Some(ConnectionIssue::ServerNotRunning);
    let view = describe(&MenuStatus::Connection(status.clone()));
    assert_eq!(view.title, TextId::StateCannotConnect);
    assert_eq!(view.tone, Tone::Warning);
    assert_eq!(
        view.notice,
        Some((
            ToastKind::Warning,
            Message::Text(TextId::IssueServerNotRunning)
        ))
    );
    assert_eq!(view.server.as_deref(), Some("192.168.1.20:39451"));
    assert!(view.retrying);
    status.phase = ConnectionPhase::Connecting;
    assert_eq!(
        describe(&MenuStatus::Connection(status.clone())).title,
        TextId::StateCannotConnect
    );
    status.issue = Some(ConnectionIssue::Other("odd failure".to_owned()));
    assert_eq!(
        describe(&MenuStatus::Connection(status)).notice,
        Some((ToastKind::Warning, Message::Raw("odd failure".to_owned())))
    );
}

#[test]
fn established_sessions_show_protocol_and_compatibility() {
    let mut status = connection(ConnectionPhase::Streaming);
    status.negotiated = Some(ProtocolVersion { major: 0, minor: 5 });
    status.compatibility_mode = true;
    let view = describe(&MenuStatus::Connection(status));
    assert_eq!(
        (view.title, view.tone),
        (TextId::StateStreaming, Tone::Good)
    );
    assert_eq!(view.protocol, Some((0, 5)));
    assert_eq!(
        view.notice,
        Some((
            ToastKind::Warning,
            Message::Text(TextId::StateCompatibilityMode)
        ))
    );
    let idle = describe(&MenuStatus::Connection(ConnectionStatus {
        phase: ConnectionPhase::Idle,
        ..ConnectionStatus::default()
    }));
    assert_eq!(idle.title, TextId::NotConnected);
    assert_eq!(
        idle.notice,
        Some((ToastKind::Info, Message::Text(TextId::NoServerHint)))
    );
}

#[test]
fn every_issue_has_a_translated_message() {
    let issues = [
        ConnectionIssue::ServerNotRunning,
        ConnectionIssue::ServerUnreachable,
        ConnectionIssue::ServerNotResponding,
        ConnectionIssue::ServerRejectedVersion {
            proposed: ProtocolVersion { major: 0, minor: 6 },
        },
        ConnectionIssue::ServerProtocolUnsupported {
            newest: ProtocolVersion { major: 0, minor: 4 },
            oldest: ProtocolVersion { major: 0, minor: 3 },
        },
        ConnectionIssue::IncompatibleServer,
        ConnectionIssue::ConnectionLost,
        ConnectionIssue::ServerClosedSession,
    ];
    for issue in issues {
        assert!(
            matches!(issue_message(&issue), Message::Text(_)),
            "{issue:?}"
        );
    }
}

fn discovered(name: &str, ip: &str, protocol: Option<ProtocolVersion>) -> DiscoveredServer {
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

/// Three PCs on the network (connected to the first, one too old), the
/// numbers of a running stream and 45 s of latency with a short cut.
fn with_session(model: &mut MenuModel) {
    let mut busy = discovered(
        "SALA-HTPC",
        "192.168.1.77",
        Some(ProtocolVersion::new(0, 7)),
    );
    busy.busy = true;
    model.connect.servers = vec![
        discovered(
            "DESKTOP-K7Q2M9X",
            "192.168.1.42",
            Some(ProtocolVersion::new(0, 7)),
        ),
        busy,
        discovered("PORTATIL", "192.168.1.80", None),
    ];
    model.connect.target = Some(model.connect.servers[0].endpoints);
    model.connect.remembered = model.connect.target;
    model.stats = StatsView {
        resolution: Some((3_648, 2_048)),
        codec: Some("HEVC"),
        frames_per_second: Some(72.0),
        latency_ms: Some((38.0, 52.0)),
        late_frames: 3,
        round_trip_ms: Some(4.2),
        ..StatsView::default()
    };
    for index in 0..snail_ui::LATENCY_WINDOW {
        let t = index as f32;
        let sample =
            37.0 + (t * 0.3).sin() * 3.0 + if (30..35).contains(&index) { 14.0 } else { 0.0 };
        model
            .latency_history
            .push((!(60..64).contains(&index)).then_some(sample));
    }
}

fn streaming_with_settings() -> MenuModel {
    let mut status = connection(ConnectionPhase::Streaming);
    status.negotiated = Some(ProtocolVersion::new(0, 7));
    let mut model = model(MenuStatus::Connection(status));
    let u32_range = |minimum, maximum, step| SettingRange::U32 {
        minimum,
        maximum,
        step,
    };
    let entry = |id, value, range, apply| SettingDescriptor {
        id,
        value,
        range,
        apply,
    };
    model.remote.settings = RemoteSettings {
        available: true,
        snapshot: Some(RemoteSnapshot {
            revision: 1,
            settings: vec![
                entry(
                    SettingId::BITRATE_KBPS,
                    SettingValue::U32(70_000),
                    u32_range(1_000, 100_000, 1_000),
                    SettingApply::Live,
                ),
                entry(
                    SettingId::RENDER_SCALE_PERCENT,
                    SettingValue::U32(100),
                    u32_range(50, 150, 5),
                    SettingApply::Live,
                ),
                entry(
                    SettingId::EYE_WIDTH,
                    SettingValue::U32(1_600),
                    u32_range(256, 2_560, 16),
                    SettingApply::RestartsStream,
                ),
                entry(
                    SettingId::EYE_HEIGHT,
                    SettingValue::U32(1_792),
                    u32_range(256, 2_560, 16),
                    SettingApply::RestartsStream,
                ),
                entry(
                    SettingId::REFRESH_HZ,
                    SettingValue::U32(90),
                    u32_range(60, 120, 1),
                    SettingApply::RestartsStream,
                ),
                entry(
                    SettingId::CODEC,
                    SettingValue::Enum(0),
                    SettingRange::Enum { options: 3 },
                    SettingApply::NextLaunch,
                ),
                entry(
                    SettingId::ABR,
                    SettingValue::Bool(true),
                    SettingRange::Bool,
                    SettingApply::Live,
                ),
                entry(
                    SettingId::AUTO_DRS,
                    SettingValue::Bool(false),
                    SettingRange::Bool,
                    SettingApply::Live,
                ),
                entry(
                    SettingId::RESAMPLE,
                    SettingValue::Enum(1),
                    SettingRange::Enum { options: 3 },
                    SettingApply::Live,
                ),
            ],
        }),
        pending: None,
        last_result: None,
        ..RemoteSettings::default()
    };
    model
}

/// A v0.7 session showing desktop `showing` (or a VR app) with two monitors.
fn desktop_session(showing: Option<u32>) -> MenuModel {
    let mut model = streaming_with_settings();
    let monitor = |id, name: &str, width, height| crate::desktop::DesktopMonitor {
        id,
        kind: snail_protocol::SourceKind::Monitor,
        name: name.into(),
        width,
        height,
        refresh_millihz: 144_000,
    };
    model.desktop.view = crate::desktop::DesktopView {
        available: true,
        overlay_available: true,
        keyboard_available: false,
        monitors: vec![
            monitor(80, "DP-1", 1_920, 1_080),
            monitor(81, "HDMI-A-1", 2_560, 1_440),
        ],
        showing,
        active_source: showing,
        revision: 3,
        ..Default::default()
    };
    model
}

#[test]
fn desktop_page_picks_monitors_and_shapes_the_screen() {
    let mut panel = panel();
    let mut model = desktop_session(Some(80));
    model.tab = tab_index(Tab::Desktop);
    // Monitors share the row: the second half is HDMI-A-1.
    let second = Point::new(
        CONTENT.x + CONTENT.w * 0.75,
        CONTENT.y + LABEL + CONTROL * 0.5,
    );
    let actions = click(&mut panel, &mut model, second);
    assert_eq!(actions.desktop_source, Some(81));
    // The curved toggle sits under the two sliders.
    let theme = Theme::default();
    let toggle_y = CONTENT.y
        + LABEL
        + CONTROL
        + theme.gap * 2.0
        + theme.row_height * 1.3 * 2.0
        + theme.row_height * 0.5;
    let toggle = Point::new(CONTENT.x + CONTENT.w - 40.0, toggle_y);
    let actions = click(&mut panel, &mut model, toggle);
    assert!(actions.desktop_layout_changed);
    assert!(!model.desktop.layout.curved);

    // Without DESKTOP_V1 nothing can be picked.
    let mut model = model_with_tab(MenuStatus::NotConfigured, Tab::Desktop);
    let actions = click(&mut panel, &mut model, second);
    assert_eq!(actions.desktop_source, None);
}

#[test]
fn desktop_page_toggle_vr_desktop_button_fires_in_immersive_mode() {
    let mut panel = panel();
    let mut model = desktop_session(None);
    model.tab = tab_index(Tab::Desktop);
    let theme = Theme::default();
    // Bottom row: Recenter on left, ToggleVrDesktop on right.
    let row_y = CONTENT.y
        + LABEL
        + CONTROL
        + LABEL // DesktopVrRunning hint when showing.is_none()
        + theme.gap * 2.0
        + theme.row_height * 1.3 * 2.0
        + theme.row_height
        + theme.gap
        + CONTROL * 0.5;
    let overlay_btn = Point::new(CONTENT.x + CONTENT.w * 0.7, row_y);
    let actions = click(&mut panel, &mut model, overlay_btn);
    assert!(actions.toggle_vr_desktop);
    assert!(actions.close);

    // When overlay is unavailable, the button is absent.
    model.desktop.view.overlay_available = false;
    let actions = click(&mut panel, &mut model, overlay_btn);
    assert!(!actions.toggle_vr_desktop);
}

fn model_with_tab(status: MenuStatus, tab: Tab) -> MenuModel {
    let mut model = model(status);
    model.tab = tab_index(tab);
    model
}

#[test]
fn every_tab_renders_in_both_languages() {
    let mut models = vec![
        model(MenuStatus::NotConfigured),
        model(MenuStatus::SettingsRejected),
        streaming_with_settings(),
    ];
    let mut idle = model(MenuStatus::Connection(ConnectionStatus {
        phase: ConnectionPhase::Idle,
        ..ConnectionStatus::default()
    }));
    idle.connect.servers = vec![
        discovered("desk", "192.168.1.20", Some(ProtocolVersion::new(0, 7))),
        discovered("old laptop", "192.168.1.30", None),
    ];
    idle.display_refresh = DisplayRefresh::new(72.0, &[72.0, 90.0, 120.0]);
    idle.stats.resolution = Some((1_600, 1_792));
    idle.stats.latency_ms = Some((38.0, 52.0));
    models.push(idle);
    models.push(desktop_session(Some(80)));
    models.push(desktop_session(None));
    for model in &mut models {
        for language in [0, 1] {
            model.language = LANGUAGES[language];
            let mut seen = Vec::new();
            // Brightness is a lens sub-tab: flat, it shows General.
            for tab in 0..Tab::SIDEBAR {
                model.tab = tab;
                let mut panel = panel();
                panel.set_language(model.ui_language());
                frame(&mut panel, model, PointerInput::default());
                seen.push(canvas_hash(panel.canvas()));
            }
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), Tab::SIDEBAR, "each tab looks different");
        }
    }
    // The manual IP page too.
    let mut manual = model(MenuStatus::NotConfigured);
    manual.connect.manual = Some("10.0.".to_owned());
    manual.connect.manual_invalid = true;
    frame(&mut panel(), &mut manual, PointerInput::default());
}

#[test]
fn sidebar_switches_tabs() {
    let mut panel = panel();
    let mut model = model(MenuStatus::NotConfigured);
    let row = Theme::default().row_height;
    let stats = tab_index(Tab::Stats) as f32;
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(24.0 + 60.0, CONTENT.y + row * stats + row * 0.4),
    );
    assert!(actions.tab_changed);
    assert_eq!(model.current_tab(), Tab::Stats);
}

#[test]
fn clicking_a_discovered_pc_connects_to_it() {
    let mut panel = panel();
    let mut model = model(MenuStatus::NotConfigured);
    model.connect.servers = vec![
        discovered("old laptop", "192.168.1.30", None),
        discovered("desk", "192.168.1.20", Some(ProtocolVersion::new(0, 7))),
    ];
    // List below the 40 px title and a gap; rows with subtitles are
    // row_height + 12 px tall.
    let row = Theme::default().row_height + 12.0;
    let row_center = |index: f32| {
        Point::new(
            CONTENT.x + 200.0,
            CONTENT.y + 52.0 + row * index + row * 0.5,
        )
    };
    let incompatible = click(&mut panel, &mut model, row_center(0.0));
    assert_eq!(incompatible.connect, None, "no common protocol");
    let actions = click(&mut panel, &mut model, row_center(1.0));
    let request = actions.connect.unwrap();
    assert_eq!(request.endpoints, model.connect.servers[1].endpoints);
    assert_eq!(request.server_id, Some([4; 16]));
}

#[test]
fn manual_ip_is_typed_on_the_keypad() {
    let mut panel = panel();
    let mut model = model(MenuStatus::NotConfigured);
    let right = Rect::new(
        CONTENT.x + CONTENT.w * 0.6,
        CONTENT.y,
        CONTENT.w * 0.4,
        CONTENT.h,
    );
    click_until(&mut panel, &mut model, right, |model, _| {
        model.connect.manual.is_some()
    });
    // Keypad on the right half: rows 1-2-3 / 4-5-6 / 7-8-9 / . 0 ⌫.
    let theme = Theme::default();
    let left_w = ((CONTENT.w - theme.padding) * 0.5).round();
    let keypad_x = CONTENT.x + left_w + theme.padding;
    let keypad_w = CONTENT.right() - keypad_x;
    let cell_w = (keypad_w - 2.0 * theme.gap) / 3.0;
    let cell_h = (KEYPAD - 3.0 * theme.gap) / 4.0;
    let key = |label: char| {
        let index = "123456789.0".find(label).unwrap();
        let (row, column) = (index / 3, index % 3);
        Point::new(
            keypad_x + (cell_w + theme.gap) * column as f32 + cell_w * 0.5,
            CONTENT.y + (cell_h + theme.gap) * row as f32 + cell_h * 0.5,
        )
    };
    // An invalid address is refused and explained.
    let connect = Point::new(CONTENT.x + left_w * 0.75, CONTENT.bottom() - CONTROL * 0.5);
    for label in "10.0".chars() {
        click(&mut panel, &mut model, key(label));
    }
    assert!(click(&mut panel, &mut model, connect).connect.is_none());
    assert!(model.connect.manual_invalid);
    for label in ".0.7".chars() {
        click(&mut panel, &mut model, key(label));
    }
    assert!(!model.connect.manual_invalid, "typing clears the warning");
    assert_eq!(model.connect.manual.as_deref(), Some("10.0.0.7"));
    let actions = click(&mut panel, &mut model, connect);
    assert_eq!(
        actions.connect.map(|request| request.endpoints),
        parse_manual_ip("10.0.0.7")
    );
    assert_eq!(model.connect.manual, None, "page closes after connecting");
}

#[test]
fn stream_presets_and_switches_edit_the_pc_settings() {
    let mut panel = panel();
    let mut model = streaming_with_settings();
    model.tab = tab_index(Tab::Stream);
    assert_eq!(model.remote.preset(), Some(2), "whatever the resampling");
    // "Low" is the first segment of the preset row.
    let low = Point::new(CONTENT.x + 60.0, CONTENT.y + LABEL + CONTROL * 0.5);
    click(&mut panel, &mut model, low);
    assert_eq!(model.remote.preset(), Some(0));
    assert_eq!(model.remote.u32(SettingId::EYE_WIDTH), Some(1_280));
    // ABR switch: left column, after the preset row and the sliders.
    let theme = Theme::default();
    let switches_y = CONTENT.y + LABEL + CONTROL + theme.gap + SLIDER + theme.gap;
    let abr = Point::new(CONTENT.x + 100.0, switches_y + theme.row_height * 0.5);
    click(&mut panel, &mut model, abr);
    assert_eq!(model.remote.bool(SettingId::ABR), Some(false));
    // The three values of "Low" and the switch.
    let edits = model.remote.take_edits();
    assert_eq!(edits.len(), 4, "{edits:?}");
}

#[test]
fn stream_auto_drs_toggle_is_independent_and_visible_in_both_languages() {
    let mut panel = panel();
    let mut model = streaming_with_settings();
    model.tab = tab_index(Tab::Stream);
    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        snapshot.settings.extend([
            SettingDescriptor {
                id: SettingId::DRS_MIN_PERCENT,
                value: SettingValue::U32(70),
                range: SettingRange::U32 {
                    minimum: 50,
                    maximum: 150,
                    step: 5,
                },
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::DRS_MAX_PERCENT,
                value: SettingValue::U32(100),
                range: SettingRange::U32 {
                    minimum: 50,
                    maximum: 150,
                    step: 5,
                },
                apply: SettingApply::Live,
            },
        ]);
    }
    let theme = Theme::default();
    let switches_y = CONTENT.y + LABEL + CONTROL + theme.gap + SLIDER + theme.gap;
    let drs = Point::new(
        CONTENT.x + CONTENT.w * 0.75,
        switches_y + theme.row_height * 0.5,
    );

    for language in [0, 1] {
        model.language = LANGUAGES[language];
        panel.set_language(model.ui_language());
        assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(false));
        frame(&mut panel, &mut model, PointerInput::default());
        let hash_off = canvas_hash(panel.canvas());

        // Toggle Auto-DRS ON.
        click(&mut panel, &mut model, drs);
        assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(true));
        frame(&mut panel, &mut model, PointerInput::default());
        let hash_on = canvas_hash(panel.canvas());
        assert_ne!(
            hash_off, hash_on,
            "Auto-DRS warning/status must change visuals"
        );

        // Picking a Quality preset keeps Auto-DRS independent (still ON).
        let low = Point::new(CONTENT.x + 60.0, CONTENT.y + LABEL + CONTROL * 0.5);
        click(&mut panel, &mut model, low);
        assert_eq!(model.remote.preset(), Some(0));
        assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(true));

        // Toggle Auto-DRS OFF again.
        click(&mut panel, &mut model, drs);
        assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(false));
        let _ = model.remote.take_edits();
    }

    // Verify vertical budget with toast visible never overflows CONTENT.
    let total_height = (LABEL + CONTROL + theme.gap)
        + (SLIDER + theme.gap)
        + (theme.row_height + theme.gap)
        + 2.0 * (LABEL + CONTROL + theme.gap)
        + LABEL
        + 56.0;
    assert!(
        total_height <= CONTENT.h,
        "stream page overflows CONTENT ({total_height} > {})",
        CONTENT.h
    );
}

#[test]
fn audio_page_renders_and_toggles_audio_and_microphone_settings_without_overflow() {
    let mut panel = panel();
    let mut model = streaming_with_settings();
    model.tab = tab_index(Tab::Audio);
    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        snapshot.settings.extend([
            SettingDescriptor {
                id: SettingId::AUDIO_ENABLED,
                value: SettingValue::Bool(true),
                range: SettingRange::Bool,
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::AUDIO_VOLUME_PERCENT,
                value: SettingValue::U32(100),
                range: SettingRange::U32 {
                    minimum: 0,
                    maximum: 150,
                    step: 5,
                },
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::MIC_ENABLED,
                value: SettingValue::Bool(true),
                range: SettingRange::Bool,
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::MIC_GAIN_PERCENT,
                value: SettingValue::U32(100),
                range: SettingRange::U32 {
                    minimum: 0,
                    maximum: 200,
                    step: 5,
                },
                apply: SettingApply::Live,
            },
        ]);
    }
    frame(&mut panel, &mut model, PointerInput::default());
    let theme = Theme::default();
    let audio_toggle = Point::new(CONTENT.x + 120.0, CONTENT.y + theme.row_height * 0.5);
    click(&mut panel, &mut model, audio_toggle);
    assert_eq!(model.remote.bool(SettingId::AUDIO_ENABLED), Some(false));

    let mic_toggle = Point::new(
        CONTENT.x + CONTENT.w * 0.75,
        CONTENT.y + theme.row_height * 0.5,
    );
    click(&mut panel, &mut model, mic_toggle);
    assert_eq!(model.remote.bool(SettingId::MIC_ENABLED), Some(false));

    // Sliders sit well inside CONTENT bounds (no vertical clipping).
    let slider_y = CONTENT.y + theme.row_height + theme.gap * 2.0 + SLIDER * 0.7;
    assert!(slider_y < CONTENT.bottom() - 100.0);
    let vol_slider_low = Point::new(CONTENT.x + 20.0, slider_y);
    click(&mut panel, &mut model, vol_slider_low);
    assert!(
        model
            .remote
            .u32(SettingId::AUDIO_VOLUME_PERCENT)
            .is_some_and(|v| v < 100),
        "volume slider must be interactive inside CONTENT"
    );
}

#[test]
fn display_page_edits_the_desktop_video_settings() {
    let mut panel = panel();
    let mut model = streaming_with_settings();
    model.tab = tab_index(Tab::Display);
    model.display_refresh = DisplayRefresh::new(72.0, &[72.0, 90.0, 120.0]);
    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        snapshot.settings.extend([
            SettingDescriptor {
                id: SettingId::DESKTOP_RESOLUTION,
                value: SettingValue::Enum(0),
                range: SettingRange::Enum { options: 4 },
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::DESKTOP_BITRATE_KBPS,
                value: SettingValue::U32(20_000),
                range: SettingRange::U32 {
                    minimum: 2_000,
                    maximum: 50_000,
                    step: 1_000,
                },
                apply: SettingApply::Live,
            },
        ]);
    }
    frame(&mut panel, &mut model, PointerInput::default());
    if let Ok(path) = std::env::var("SNAILXR_MENU_PPM") {
        let canvas = panel.canvas();
        let bounds = canvas.bounds();
        let (w, h) = (bounds.w as usize, bounds.h as usize);
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        for pixel in canvas.pixels() {
            ppm.extend_from_slice(&pixel[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }
    // Rows: refresh, optics, then the desktop video section.
    let theme = Theme::default();
    let section_top = CONTENT.y + (LABEL + CONTROL + theme.gap * 2.0) * 2.0;
    let seven_twenty = Point::new(
        CONTENT.x + CONTENT.w * 0.625,
        section_top + LABEL * 2.0 + CONTROL * 0.5,
    );
    assert!(seven_twenty.y < CONTENT.bottom());
    click(&mut panel, &mut model, seven_twenty);
    assert_eq!(model.remote.choice(SettingId::DESKTOP_RESOLUTION), Some(2));
    let slider_y = section_top + LABEL * 2.0 + CONTROL + theme.gap + SLIDER * 0.7;
    assert!(slider_y < CONTENT.bottom(), "the bitrate slider fits");
    click(
        &mut panel,
        &mut model,
        Point::new(CONTENT.x + 20.0, slider_y),
    );
    assert!(model
        .remote
        .u32(SettingId::DESKTOP_BITRATE_KBPS)
        .is_some_and(|kbps| kbps < 20_000));
    // Even with the taller RefreshUnavailable notice (64 px instead of CONTROL),
    // the desktop video section + hint must still fit inside CONTENT.
    let unavailable_bottom = CONTENT.y
        + (LABEL + 64.0 + theme.gap * 2.0)
        + (LABEL + CONTROL + theme.gap * 2.0)
        + (LABEL * 2.0 + CONTROL + theme.gap + SLIDER + LABEL);
    assert!(
        unavailable_bottom <= CONTENT.bottom(),
        "desktop video section overflows with RefreshUnavailable ({unavailable_bottom} > {})",
        CONTENT.bottom()
    );
}

fn with_body(mut model: MenuModel, tracking: u8) -> MenuModel {
    use snail_protocol::{BodyPosture, BodyResult, BodyStatus, Sequence};
    model.tab = tab_index(Tab::Body);
    let enumerated = |id, value, options| SettingDescriptor {
        id,
        value: SettingValue::Enum(value),
        range: SettingRange::Enum { options },
        apply: SettingApply::Live,
    };
    let percent = |id, value, minimum, maximum| SettingDescriptor {
        id,
        value: SettingValue::U32(value),
        range: SettingRange::U32 {
            minimum,
            maximum,
            step: 5,
        },
        apply: SettingApply::Live,
    };
    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        snapshot.settings.extend([
            enumerated(SettingId::BODY_TRACKING, tracking, 4),
            SettingDescriptor {
                id: SettingId::BODY_HEIGHT_CM,
                value: SettingValue::U32(0),
                range: SettingRange::U32 {
                    minimum: 0,
                    maximum: 220,
                    step: 1,
                },
                apply: SettingApply::Live,
            },
            percent(SettingId::BODY_SMOOTHING_PERCENT, 50, 0, 100),
            percent(SettingId::BODY_STEP_LENGTH_PERCENT, 100, 50, 150),
            enumerated(SettingId::BODY_SIT_MODE, 0, 3),
        ]);
    }
    model.remote.settings.body.available = true;
    model.remote.settings.body.status = Some(BodyStatus {
        sequence: Sequence::new(0),
        result: BodyResult::Report,
        calibrated: true,
        calibrating_percent: None,
        posture: BodyPosture::Standing,
        trackers: [0, 3, 6, 8][usize::from(tracking)],
        publishing: [0, 3, 6, 8][usize::from(tracking)],
        height_mm: 1_750,
    });
    model
}

/// Centre of body page button `i` (calibrate, floor, feet).
fn body_button(i: f32) -> Point {
    let theme = Theme::default();
    let y = CONTENT.y + LABEL + CONTROL + theme.gap * 2.0 + LABEL + CONTROL * 0.5;
    let column = (CONTENT.w - theme.padding * 2.0) / 3.0;
    Point::new(CONTENT.x + (column + theme.padding) * i + column * 0.5, y)
}

#[test]
fn body_page_needs_a_pc_with_body_trackers() {
    let mut panel = panel();
    let mut model = with_body(streaming_with_settings(), 2);
    model.remote.settings.body.available = false;
    let segments = Point::new(
        CONTENT.x + CONTENT.w * 0.875,
        CONTENT.y + LABEL + CONTROL * 0.5,
    );
    for point in [
        segments,
        body_button(0.0),
        body_button(1.0),
        body_button(2.0),
    ] {
        let actions = click(&mut panel, &mut model, point);
        assert!(!actions.body_calibrate && actions.body_request.is_none());
    }
    assert!(!model.remote.has_edits());
}

#[test]
fn body_page_switches_trackers_calibrates_and_edits_settings() {
    use snail_protocol::BodyRequest;
    let mut panel = panel();
    let mut model = with_body(streaming_with_settings(), 2);
    frame(&mut panel, &mut model, PointerInput::default());
    if let Ok(path) = std::env::var("SNAILXR_MENU_PPM") {
        let canvas = panel.canvas();
        let bounds = canvas.bounds();
        let (w, h) = (bounds.w as usize, bounds.h as usize);
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        for pixel in canvas.pixels() {
            ppm.extend_from_slice(&pixel[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }
    let theme = Theme::default();
    // Trackers: Off | 3 | 6 | 8 → pick 8.
    let segments_y = CONTENT.y + LABEL + CONTROL * 0.5;
    click(
        &mut panel,
        &mut model,
        Point::new(CONTENT.x + CONTENT.w * 0.875, segments_y),
    );
    assert_eq!(model.remote.choice(SettingId::BODY_TRACKING), Some(3));

    // Buttons below the state line.
    let buttons_y = CONTENT.y + LABEL + CONTROL + theme.gap * 2.0 + LABEL + CONTROL * 0.5;
    let column = (CONTENT.w - theme.padding * 2.0) / 3.0;
    let at = |i: f32| {
        Point::new(
            CONTENT.x + (column + theme.padding) * i + column * 0.5,
            buttons_y,
        )
    };
    assert!(click(&mut panel, &mut model, at(0.0)).body_calibrate);
    assert_eq!(
        click(&mut panel, &mut model, at(1.0)).body_request,
        Some(BodyRequest::RecenterFloor)
    );
    assert_eq!(
        click(&mut panel, &mut model, at(2.0)).body_request,
        Some(BodyRequest::ResetFeet)
    );
    // While counting down the button cancels.
    model.body_countdown = Some(super::super::model::BodyCountdown::start(
        std::time::Instant::now(),
    ));
    assert!(click(&mut panel, &mut model, at(0.0)).body_cancel);
    model.body_countdown = None;
    // A request in flight blocks new ones.
    model.remote.settings.body.pending = Some(crate::remote_settings::PendingBody {
        request: BodyRequest::Calibrate,
        sent_as: None,
        accepted: false,
    });
    let actions = click(&mut panel, &mut model, at(2.0));
    assert!(actions.body_request.is_none());
    model.remote.settings.body.pending = None;

    // Height: the lowest notch is "Auto" (0); dragging right sets cm.
    let sliders_y = buttons_y + CONTROL * 0.5 + theme.gap + LABEL + theme.gap * 2.0 + SLIDER * 0.7;
    assert!(sliders_y + SLIDER < CONTENT.bottom(), "the sliders fit");
    let half = (CONTENT.w - theme.padding) / 2.0;
    click(
        &mut panel,
        &mut model,
        Point::new(CONTENT.x + half - 10.0, sliders_y),
    );
    assert!(model
        .remote
        .u32(SettingId::BODY_HEIGHT_CM)
        .is_some_and(|cm| cm >= 120));
    click(
        &mut panel,
        &mut model,
        Point::new(CONTENT.x + half + theme.padding + 10.0, sliders_y),
    );
    assert!(model
        .remote
        .u32(SettingId::BODY_SMOOTHING_PERCENT)
        .is_some_and(|p| p < 50));
}

#[test]
fn body_page_turned_off_only_offers_the_switch() {
    let mut panel = panel();
    let mut model = with_body(streaming_with_settings(), 0);
    for i in [0.0, 1.0, 2.0] {
        let actions = click(&mut panel, &mut model, body_button(i));
        assert!(!actions.body_calibrate && actions.body_request.is_none());
    }
    assert!(!model.remote.has_edits());
}

#[test]
fn display_page_requests_a_refresh_rate() {
    let mut panel = panel();
    let mut model = model(MenuStatus::NotConfigured);
    model.tab = tab_index(Tab::Display);
    model.display_refresh = DisplayRefresh::new(72.0, &[72.0, 90.0, 120.0]);
    let ninety = Point::new(
        CONTENT.x + CONTENT.w * 0.5,
        CONTENT.y + LABEL + CONTROL * 0.5,
    );
    let actions = click(&mut panel, &mut model, ninety);
    assert_eq!(actions.refresh_hz, Some(90.0));
    assert_eq!(model.display_refresh.current_hz, 90.0);
}

#[test]
fn close_button_and_language_still_work() {
    let mut panel = panel();
    let mut model = model(MenuStatus::NotConfigured);
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(1280.0 - 24.0 - 32.0, 24.0 + 32.0),
    );
    assert!(actions.close);
    model.tab = tab_index(Tab::General);
    frame(&mut panel, &mut model, PointerInput::default());
    let english = canvas_hash(panel.canvas());
    let half = ((CONTENT.w - 24.0) * 0.5).floor();
    let espanol = Point::new(CONTENT.x + half * 0.75, CONTENT.y + 40.0 + CONTROL * 0.5);
    let actions = click(&mut panel, &mut model, espanol);
    assert!(actions.language_changed);
    assert_eq!(model.ui_language(), Language::Spanish);
    panel.set_language(model.ui_language());
    frame(&mut panel, &mut model, PointerInput::default());
    assert_ne!(canvas_hash(panel.canvas()), english);
}

/// Page area of the General screen on the «Rocío» lens.
/// Lens model on `tab`, connected and streaming from a PC with a long
/// discovered name.
fn lens_model(tab: Tab) -> MenuModel {
    let mut model = model(MenuStatus::Connection(connection(
        ConnectionPhase::Streaming,
    )));
    model.rocio = true;
    model.tab = tab_index(tab);
    model
}

#[test]
fn lens_header_has_no_recenter_and_still_closes() {
    let header = Rect::new(
        LENS_PX.x + 24.0,
        LENS_PX.y + 24.0,
        LENS_PX.w - 48.0,
        LENS_HEADER,
    );
    for tab in [Tab::Stream, Tab::General] {
        let mut panel = panel();
        let mut model = lens_model(tab);
        let mut x = header.x + 4.0;
        while x < header.right() - LENS_CLOSE - 4.0 {
            for y in [header.y + 20.0, header.center().y, header.bottom() - 12.0] {
                let actions = click(&mut panel, &mut model, Point::new(x, y));
                assert!(!actions.desktop_recenter, "{tab:?} at {x},{y}");
                assert!(!actions.close, "{tab:?} at {x},{y}");
            }
            x += 24.0;
        }
        let close = Point::new(header.right() - LENS_CLOSE * 0.5, header.center().y);
        assert!(click(&mut panel, &mut model, close).close, "{tab:?}");
    }
}

#[test]
fn lens_header_switches_sub_tabs() {
    let mut panel = panel();
    let mut model = lens_model(Tab::Stream);
    let header = LENS_PX.inset(24.0);
    let tabs_right = header.right() - LENS_CLOSE - 24.0;
    let display = Point::new(
        tabs_right - LENS_TABS_W * 0.25,
        header.y + LENS_HEADER * 0.5,
    );
    let actions = click(&mut panel, &mut model, display);
    assert!(actions.tab_changed);
    assert_eq!(model.current_tab(), Tab::Display);

    // The page fades and the tab's liquid flows (HUD-9), then both
    // land on what a lens opened on Display shows.
    assert!(panel.animating());
    let mut t = 0.0;
    while panel.animating() {
        t += 1.0 / 72.0;
        assert!(t < 0.5, "still moving at {t} s");
        panel.set_time(t);
        frame(&mut panel, &mut model, PointerInput::default());
    }
    let mut fresh = super::tests::panel();
    let mut opened = lens_model(Tab::Display);
    frame(&mut fresh, &mut opened, PointerInput::default());
    assert_eq!(canvas_hash(panel.canvas()), canvas_hash(fresh.canvas()));
}

#[test]
fn lens_header_texts_fit_in_every_appearance_and_language() {
    use super::super::rocio::Bubble;
    let inner = LENS_PX.w - 48.0 - LENS_CLOSE - 24.0;
    let with_tabs = inner - LENS_TABS_W - 24.0;
    // A long PC name, as Windows hostnames go.
    let pc = "DESKTOP-K7Q2M9X";
    let states = [
        TextId::NotConnected,
        TextId::StateConnecting,
        TextId::StateCannotConnect,
        TextId::StateSyncingClock,
        TextId::StateWaitingShort,
        TextId::StateStreaming,
        TextId::StateStopped,
    ];
    for appearance in snail_ui::Appearance::CLASSIC {
        let mut fonts = snail_ui::Fonts::with_set(appearance.font_category().set()).unwrap();
        let theme = appearance.theme();
        let title = theme.text_style(TextRole::Title);
        let small = theme.text_style(TextRole::Small);
        for language in LANGUAGES {
            for bubble in Bubble::ALL {
                let room = if bubble.tabs().len() > 1 {
                    with_tabs
                } else {
                    inner
                };
                let text = bubble.label().text(language);
                let width = fonts.measure(title, text);
                assert!(width <= room, "{text} in {appearance:?}: {width}");
                let bold = theme.text_style(TextRole::BodyStrong);
                let cell = LENS_TABS_W / 2.0 - 8.0 - 12.0;
                for tab in bubble.tabs().iter().filter(|_| bubble.tabs().len() > 1) {
                    let text = tab.label().text(language);
                    let width = fonts.measure(bold, text);
                    assert!(width <= cell, "{text} in {appearance:?}: {width}");
                }
            }
            for state in states {
                let text = format!("{} · {pc}", state.text(language));
                // Dot and its gap (`Ui::status_line`).
                let width = fonts.measure(small, &text) + 20.0;
                assert!(width <= with_tabs, "{text} in {appearance:?}: {width}");
            }
        }
    }
}

fn lens_page() -> Rect {
    let mut area = LENS_PX.inset(24.0);
    area.take_top(LENS_HEADER + 12.0);
    area
}

#[test]
fn settings_screen_picks_appearance_language_hold_watch_and_motion() {
    let mut panel = panel();
    let mut model = MenuModel {
        rocio: true,
        tab: tab_index(Tab::General),
        ..model(MenuStatus::NotConfigured)
    };
    assert_eq!(model.watch(), crate::settings::WatchSettings::default());
    frame(&mut panel, &mut model, PointerInput::default());
    let page = lens_page();

    // The third drop, on its name.
    let drops_top = page.y + SECTION_HEAD;
    let cell = page.w / 4.0;
    let cream = Point::new(page.x + cell * 2.5, drops_top + APPEARANCE_DROPS - 16.0);
    let actions = click(&mut panel, &mut model, cream);
    assert!(actions.appearance_changed);
    assert_eq!(model.appearance(), snail_ui::Appearance::CreamBubbles);

    let rows_top = drops_top + APPEARANCE_DROPS + 12.0 + RULE + 12.0;
    assert!(rows_top + FIELD_ROW * 5.0 <= page.bottom());
    let row = |index: f32| rows_top + FIELD_ROW * (index + 0.5);
    let control = page.right() - SETTINGS_CONTROL;
    let option = |x: f32, width: f32, count: f32, index: f32| {
        x + 4.0 + (width - 8.0) / count * (index + 0.5)
    };
    let point = |x: f32, index: f32| Point::new(x, row(index));

    let español = option(control, SETTINGS_CONTROL, 2.0, 1.0);
    let actions = click(&mut panel, &mut model, point(español, 0.0));
    assert!(actions.language_changed);
    assert_eq!(model.ui_language(), Language::Spanish);

    // The far end of the hold slider's track.
    let track_end = page.right() - SLIDER_READOUT - 12.0 - 22.0;
    let actions = click(&mut panel, &mut model, point(track_end, 1.0));
    assert!(actions.hold_changed);
    assert_eq!(model.hold_seconds, MenuHold::MAX_SECONDS);

    let always = option(control, SETTINGS_CONTROL, 3.0, 1.0);
    let actions = click(&mut panel, &mut model, point(always, 2.0));
    assert!(actions.watch_changed);
    let hand_w = SETTINGS_CONTROL - CLOCK_FORMAT_W - 12.0;
    let left = option(control, hand_w, 2.0, 0.0);
    click(&mut panel, &mut model, point(left, 3.0));
    let h12 = option(page.right() - CLOCK_FORMAT_W, CLOCK_FORMAT_W, 2.0, 1.0);
    click(&mut panel, &mut model, point(h12, 3.0));
    assert_eq!(
        model.watch(),
        crate::settings::WatchSettings {
            mode: crate::settings::WatchMode::Always,
            hand: crate::settings::WatchHand::Left,
            clock: crate::settings::ClockFormat::H12,
            layout: crate::settings::WatchLayout::Standard,
        }
    );

    let actions = click(&mut panel, &mut model, point(control + 40.0, 4.0));
    assert!(actions.motion_changed);
    assert!(model.reduce_motion);
    // The lens has its own close in the header: no button on the page.
    let actions = click(&mut panel, &mut model, point(page.x + 40.0, 4.0));
    assert!(!actions.close && !actions.motion_changed);
}

#[test]
fn controller_safeguards_row_shows_only_when_the_pc_has_the_setting_and_toggles_it() {
    let mut panel = panel();
    let mut model = MenuModel {
        rocio: true,
        tab: tab_index(Tab::General),
        ..streaming_with_settings()
    };
    assert_eq!(model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS), None);
    frame(&mut panel, &mut model, PointerInput::default());
    let page = lens_page();
    let rows_top = page.y + SECTION_HEAD + APPEARANCE_DROPS + 12.0 + RULE + 12.0;
    let control = page.right() - SETTINGS_CONTROL;

    // Without the setting the five rows keep the layout they always had:
    // a click where the sixth row would be does nothing.
    let sixth = Point::new(page.right() - 100.0, rows_top + FIELD_ROW * 5.5);
    click(&mut panel, &mut model, sixth);
    assert_eq!(model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS), None);

    model
        .remote
        .settings
        .snapshot
        .as_mut()
        .expect("snapshot")
        .settings
        .push(SettingDescriptor {
            id: SettingId::CONTROLLER_SAFEGUARDS,
            value: SettingValue::Bool(false),
            range: SettingRange::Bool,
            apply: SettingApply::Live,
        });
    frame(&mut panel, &mut model, PointerInput::default());
    assert_eq!(
        model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS),
        Some(false)
    );
    // Six rows share the page, so each is shorter than FIELD_ROW and the
    // last one still ends inside the page.
    let rows_h = page.bottom() - rows_top;
    let row_h = (rows_h / 6.0).min(FIELD_ROW);
    assert!((CONTROL..FIELD_ROW).contains(&row_h));
    let toggle = Point::new(page.right() - 100.0, rows_top + row_h * 5.5);
    click(&mut panel, &mut model, toggle);
    assert_eq!(
        model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS),
        Some(true)
    );
    click(&mut panel, &mut model, toggle);
    assert_eq!(
        model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS),
        Some(false)
    );
    // The reduce-motion row above it is still where it is.
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(control + 40.0, rows_top + row_h * 4.5),
    );
    assert!(actions.motion_changed);
}

#[test]
fn brightness_sub_tab_drags_in_steps_and_resets() {
    use super::super::rocio::Bubble;
    assert_eq!(
        Bubble::Settings.tabs(),
        &[Tab::General, Tab::Brightness, Tab::Body]
    );
    assert_eq!(Bubble::of_tab(Tab::Brightness), Bubble::Settings);
    let mut panel = panel();
    let mut model = MenuModel {
        rocio: true,
        tab: tab_index(Tab::Brightness),
        ..model(MenuStatus::NotConfigured)
    };
    assert_eq!(model.brightness, 100.0);
    frame(&mut panel, &mut model, PointerInput::default());
    let page = lens_page();
    let slider = page.y + FIELD_ROW * 0.5;
    let control = page.right() - SETTINGS_CONTROL;

    // The start of the track is the minimum, 20 %.
    let actions = click(&mut panel, &mut model, Point::new(control + 2.0, slider));
    assert!(actions.brightness_changed);
    assert_eq!(model.brightness, 20.0);
    // Somewhere in the middle: always a multiple of 5.
    let middle = control + (SETTINGS_CONTROL - SLIDER_READOUT) * 0.45;
    let actions = click(&mut panel, &mut model, Point::new(middle, slider));
    assert!(actions.brightness_changed);
    assert!(model.brightness > 20.0 && model.brightness < 100.0);
    assert_eq!(model.brightness % 5.0, 0.0, "{}", model.brightness);
    assert_eq!(model.brightness().percent(), model.brightness);

    // Reset brings it back to 100 %; at 100 % it changes nothing.
    let reset = Point::new(
        page.right() - BRIGHTNESS_RESET_W * 0.5,
        page.y + FIELD_ROW + 12.0 + CONTROL * 0.5,
    );
    let actions = click(&mut panel, &mut model, reset);
    assert!(actions.brightness_changed);
    assert_eq!(model.brightness, 100.0);
    let actions = click(&mut panel, &mut model, reset);
    assert!(!actions.brightness_changed);
}

#[test]
fn flat_panel_shows_brightness_on_general() {
    let render = |tab| {
        let mut panel = panel();
        let mut model = MenuModel {
            tab: tab_index(tab),
            ..model(MenuStatus::NotConfigured)
        };
        frame(&mut panel, &mut model, PointerInput::default());
        canvas_hash(panel.canvas())
    };
    assert_eq!(render(Tab::Brightness), render(Tab::General));

    let mut panel = panel();
    let mut model = MenuModel {
        tab: tab_index(Tab::General),
        ..model(MenuStatus::NotConfigured)
    };
    let theme = *panel.theme();
    let mut area = page_area(&theme, false, panel.canvas().bounds());
    let mut bottom = area.take_bottom(theme.row_height * 1.3);
    let _close = bottom.take_left(320.0_f32.min(bottom.w * 0.4));
    bottom.take_left(theme.gap * 2.0);
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(bottom.x + 20.0, bottom.center().y),
    );
    assert!(actions.brightness_changed);
    assert_eq!(model.brightness, 20.0);
}

#[test]
fn settings_texts_fit_in_every_appearance_and_language() {
    let page = lens_page();
    let label = page.w - SETTINGS_CONTROL - 24.0;
    let cell = |width: f32, count: f32| (width - 8.0) / count - 24.0;
    let hand_w = SETTINGS_CONTROL - CLOCK_FORMAT_W - 12.0;
    for appearance in snail_ui::Appearance::CLASSIC {
        let mut fonts = snail_ui::Fonts::with_set(appearance.font_category().set()).unwrap();
        let theme = appearance.theme();
        let body = theme.text_style(TextRole::Body);
        let strong = theme.text_style(TextRole::BodyStrong);
        let dim = theme.text_style(TextRole::Dim);
        let eyebrow = theme.text_style(TextRole::Eyebrow);
        for language in LANGUAGES {
            let tr = |id: TextId| id.text(language);
            let mut fits = |style, text: &str, room: f32| {
                let width = fonts.measure(style, text);
                assert!(width <= room, "{text} in {appearance:?}: {width} > {room}");
                width
            };
            let version = format!("{} {}", tr(TextId::Version), crate::APP_VERSION);
            let used = fits(eyebrow, tr(TextId::Appearance), page.w);
            fits(dim, &version, page.w - used - 24.0);
            for name in snail_ui::Appearance::CLASSIC.map(|a| a.name()) {
                fits(strong, name, page.w / 4.0 - 12.0);
            }
            for title in [
                TextId::Language,
                TextId::MenuHoldTime,
                TextId::WatchShow,
                TextId::WatchHandAndFormat,
                TextId::ReduceMotion,
                TextId::VrBrightness,
            ] {
                fits(body, tr(title), label);
            }
            let room = page.w - SAFEGUARDS_CONTROL - 24.0;
            fits(body, tr(TextId::ControllerSafeguards), room);
            fits(dim, tr(TextId::ControllerSafeguardsHelp), room);
            for help in [
                TextId::HoldStickToToggle,
                TextId::ReduceMotionHelp,
                TextId::VrBrightnessHelp,
            ] {
                fits(dim, tr(help), label);
            }
            fits(
                strong,
                tr(TextId::ResetBrightness),
                BRIGHTNESS_RESET_W - 48.0,
            );
            for tab in [TextId::TabGeneral, TextId::TabBrightness] {
                fits(strong, tr(tab), cell(LENS_TABS_W, 2.0));
            }
            for name in LANGUAGES.map(Language::native_name) {
                fits(strong, name, cell(SETTINGS_CONTROL, 2.0));
            }
            for show in [TextId::WatchOnLook, TextId::WatchAlways, TextId::WatchNever] {
                fits(strong, tr(show), cell(SETTINGS_CONTROL, 3.0));
            }
            for hand in [TextId::HandLeft, TextId::HandRight] {
                fits(strong, tr(hand), cell(hand_w, 2.0));
            }
            for format in ["24 h", "12 h"] {
                fits(strong, format, cell(CLOCK_FORMAT_W, 2.0));
            }
            let metrics = fonts.line_metrics(dim);
            let line_height = (metrics.ascent - metrics.descent + metrics.line_gap).ceil();
            let lines = fonts
                .wrap(dim, tr(TextId::BrightnessKeepsMenu), page.w)
                .len();
            assert!(
                lines as f32 * line_height <= FIELD_ROW,
                "BrightnessKeepsMenu wrapped to {lines} lines ({} px > {FIELD_ROW})",
                lines as f32 * line_height
            );
        }
    }
}

/// With `SNAIL_ROCIO_PREVIEW=dir`, writes the Settings lens and its
/// Brightness sub-tab in every appearance and language
/// (`settings_<appearance>_<lang>.ppm`, `brightness_…`).
#[test]
fn settings_preview_in_every_appearance() {
    let Some(dir) = std::env::var_os("SNAIL_ROCIO_PREVIEW") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (index, appearance) in snail_ui::Appearance::CLASSIC.into_iter().enumerate() {
        for (language, code) in [(0, "en"), (1, "es")] {
            for (tab, name) in [(Tab::General, "settings"), (Tab::Brightness, "brightness")] {
                let mut panel = Panel::with_appearance(1280, 800, appearance).unwrap();
                let mut model = MenuModel {
                    rocio: true,
                    tab: tab_index(tab),
                    appearance: index,
                    language: LANGUAGES[language],
                    brightness: 60.0,
                    ..model(MenuStatus::NotConfigured)
                };
                panel.set_language(model.ui_language());
                frame(&mut panel, &mut model, PointerInput::default());
                let path = std::path::Path::new(&dir)
                    .join(format!("{name}_{}_{code}.ppm", appearance.key()));
                std::fs::write(
                    path,
                    snail_ui::encode_ppm(panel.canvas(), Color::hex(0x2B3036)),
                )
                .unwrap();
            }
        }
    }
}

/// With `SNAIL_ROCIO_PREVIEW=dir`, writes the lens of every drop while
/// streaming, in every appearance and language
/// (`lens_<tab>_<appearance>_<lang>.ppm`): the header shows its status
/// sentence and, on Imagen, its sub-tabs.
#[test]
fn lens_preview_in_every_appearance() {
    let Some(dir) = std::env::var_os("SNAIL_ROCIO_PREVIEW") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (index, appearance) in snail_ui::Appearance::CLASSIC.into_iter().enumerate() {
        for (language, code) in [(0, "en"), (1, "es")] {
            for tab in [
                Tab::Connect,
                Tab::Stream,
                Tab::Display,
                Tab::Audio,
                Tab::Stats,
            ] {
                let mut panel = Panel::with_appearance(1280, 800, appearance).unwrap();
                let mut model = MenuModel {
                    rocio: true,
                    tab: tab_index(tab),
                    appearance: index,
                    language: LANGUAGES[language],
                    ..imagen_lens(tab)
                };
                with_session(&mut model);
                panel.set_language(model.ui_language());
                frame(&mut panel, &mut model, PointerInput::default());
                let name = format!("lens_{tab:?}_{}_{code}.ppm", appearance.key());
                std::fs::write(
                    std::path::Path::new(&dir).join(name.to_lowercase()),
                    snail_ui::encode_ppm(panel.canvas(), Color::hex(0x2B3036)),
                )
                .unwrap();
            }
            // The PC screen while the PC does not answer.
            let mut panel = Panel::with_appearance(1280, 800, appearance).unwrap();
            let mut status = connection(ConnectionPhase::Retrying);
            status.attempt = 3;
            status.issue = Some(ConnectionIssue::ServerUnreachable);
            let mut model = MenuModel {
                rocio: true,
                tab: tab_index(Tab::Connect),
                appearance: index,
                language: LANGUAGES[language],
                ..model(MenuStatus::Connection(status))
            };
            with_session(&mut model);
            model.stats = StatsView::default();
            panel.set_language(model.ui_language());
            frame(&mut panel, &mut model, PointerInput::default());
            let name = format!("lens_pc_offline_{}_{code}.ppm", appearance.key());
            std::fs::write(
                std::path::Path::new(&dir).join(name),
                snail_ui::encode_ppm(panel.canvas(), Color::hex(0x2B3036)),
            )
            .unwrap();
        }
    }
}

fn pairing_model(tab: Tab, phase: PairingPhase, stored: bool) -> MenuModel {
    let mut model = lens_model(tab);
    with_session(&mut model);
    model.status = MenuStatus::Connection(connection(ConnectionPhase::AwaitingPairing));
    model.pairing.view = PairingView {
        phase,
        stored,
        prompt: 1,
    };
    model
}

/// The page area of the lens, split like the pairing page splits it.
const PAIR_LEFT: Rect = Rect {
    x: 144.0,
    y: 144.0,
    w: 500.0,
    h: 600.0,
};
const PAIR_RIGHT: Rect = Rect {
    x: 668.0,
    y: 144.0,
    w: 468.0,
    h: 600.0,
};

#[test]
fn pairing_page_asks_for_a_code_only_when_pressed() {
    let mut panel = panel();
    let mut model = pairing_model(Tab::Connect, PairingPhase::Required(None), false);
    let actions = frame(&mut panel, &mut model, PointerInput::default());
    assert_eq!(actions.pairing, None, "nothing happens by itself");
    // The right half of the bottom row; the left one is «Other PCs».
    let primary = Rect::new(PAIR_LEFT.x + 270.0, PAIR_LEFT.bottom() - 60.0, 200.0, 50.0);
    let actions = click_until(&mut panel, &mut model, primary, |_, actions| {
        actions.pairing.is_some()
    });
    assert_eq!(actions.pairing, Some(PairingCommand::RequestCode));
}

#[test]
fn pairing_page_types_four_digits_before_confirming() {
    let mut panel = panel();
    let mut model = pairing_model(Tab::Connect, PairingPhase::EnterCode(None), false);
    let bottom = Rect {
        y: PAIR_RIGHT.bottom() - 60.0,
        h: 60.0,
        ..PAIR_RIGHT
    };
    let mut seen = Vec::new();
    let mut x = bottom.x + 4.0;
    model.pairing.code = "12".into();
    while x < bottom.right() {
        seen.extend(click(&mut panel, &mut model, Point::new(x, bottom.y + 30.0)).pairing);
        x += 24.0;
    }
    assert!(!seen.is_empty(), "Cancel works");
    assert!(
        seen.iter()
            .all(|command| *command == PairingCommand::Cancel),
        "two digits cannot be confirmed: {seen:?}"
    );

    model.pairing.code.clear();
    let pad = Rect {
        y: PAIR_RIGHT.y + CODE_BOX + 20.0,
        h: 300.0,
        ..PAIR_RIGHT
    };
    click_until(&mut panel, &mut model, pad, |model, _| {
        model.pairing.code.len() == CODE_DIGITS
    });
    let code = PairingCode::parse(&model.pairing.code).unwrap();
    let actions = click_until(&mut panel, &mut model, bottom, |_, actions| {
        matches!(actions.pairing, Some(PairingCommand::SubmitCode(_)))
    });
    assert_eq!(actions.pairing, Some(PairingCommand::SubmitCode(code)));
}

#[test]
fn dismissed_pairing_stays_reachable_from_the_pc_screen() {
    for rocio in [true, false] {
        let mut panel = panel();
        let mut model = pairing_model(Tab::Connect, PairingPhase::Required(None), false);
        model.rocio = rocio;
        model.pairing.dismissed = true;
        frame(&mut panel, &mut model, PointerInput::default());
        assert!(!model.pairing.page_open());
        let area = if rocio { PAIR_LEFT } else { CONTENT };
        click_until(&mut panel, &mut model, area, |model, _| {
            model.pairing.page_open()
        });
    }
}

#[test]
fn forgetting_the_pc_takes_two_presses() {
    for rocio in [true, false] {
        let mut panel = panel();
        let mut model = pairing_model(Tab::Connect, PairingPhase::Paired, true);
        model.rocio = rocio;
        let area = if rocio { PAIR_LEFT } else { CONTENT };
        let mut presses = 0;
        click_until(&mut panel, &mut model, area, |model, actions| {
            if model.pairing.confirm_forget {
                presses += 1;
                assert_eq!(actions.pairing, None, "one press only arms it");
            }
            actions.pairing == Some(PairingCommand::Forget)
        });
        assert!(presses >= 1);
    }
}

/// With `SNAIL_ROCIO_PREVIEW=<dir>`, writes the pairing screens as
/// `pair_<state>_<lang>.ppm` (lens) and `pair_flat_…` (panel).
#[test]
fn pairing_preview_in_every_state() {
    use PairingPhase as P;
    let states = [
        ("required", P::Required(None), false),
        ("rejected", P::Required(Some(PairingError::Rejected)), false),
        ("expired", P::Required(Some(PairingError::Expired)), false),
        (
            "unreachable",
            P::Required(Some(PairingError::Unreachable)),
            false,
        ),
        ("requesting", P::Requesting, false),
        ("code", P::EnterCode(None), false),
        ("wrong", P::EnterCode(Some(PairingError::WrongCode)), false),
        ("submitting", P::Submitting, false),
        ("locked", P::Locked { remaining_secs: 60 }, false),
        ("disabled", P::Disabled, false),
        ("downgrade", P::Downgrade, true),
        ("untrusted", P::Untrusted, true),
        ("storage", P::Storage, false),
        ("host_error", P::HostError, false),
        ("paired", P::Paired, true),
        ("dismissed", P::Required(None), true),
    ];
    let dir = std::env::var_os("SNAIL_ROCIO_PREVIEW");
    if let Some(dir) = &dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    for rocio in [true, false] {
        for (language, lang) in [(0, "en"), (1, "es")] {
            for (name, phase, stored) in states {
                let mut panel = panel();
                let mut model = pairing_model(Tab::Connect, phase, stored);
                model.rocio = rocio;
                model.language = LANGUAGES[language];
                model.pairing.dismissed = name == "dismissed";
                if matches!(phase, P::Submitting) {
                    model.pairing.code = "4071".into();
                } else if name == "code" {
                    model.pairing.code = "40".into();
                }
                if phase == P::Paired {
                    model.status = MenuStatus::Connection(connection(ConnectionPhase::Streaming));
                }
                panel.set_language(model.ui_language());
                frame(&mut panel, &mut model, PointerInput::default());
                let Some(dir) = &dir else { continue };
                let layout = if rocio { "pair" } else { "pair_flat" };
                std::fs::write(
                    std::path::Path::new(dir).join(format!("{layout}_{name}_{lang}.ppm")),
                    snail_ui::encode_ppm(panel.canvas(), Color::hex(0x2B3036)),
                )
                .unwrap();
            }
        }
    }
}

fn streaming_stats(latency: f32, frames: f32) -> StatsView {
    StatsView {
        resolution: Some((1_600, 1_792)),
        codec: Some("HEVC"),
        frames_per_second: Some(frames),
        latency_ms: Some((latency, 52.0)),
        late_frames: 0,
        round_trip_ms: Some(4.2),
        ..StatsView::default()
    }
}

#[test]
fn stats_regions_repaint_only_what_changed_and_match_a_full_repaint() {
    for rocio in [false, true] {
        let mut model = lens_model(Tab::Stats);
        model.rocio = rocio;
        model.stats = streaming_stats(38.0, 72.0);
        for index in 0..30 {
            model.latency_history.push(Some(36.0 + (index % 5) as f32));
        }
        let mut live = Panel::with_appearance(1280, 800, Appearance::CreamBubbles).unwrap();
        frame(&mut live, &mut model, PointerInput::default());
        let before = std::mem::replace(&mut model.stats, streaming_stats(41.0, 72.0));
        let bounds = live.canvas().bounds();
        let regions = stats_live_regions(live.theme(), bounds, &model, &before).unwrap();
        // Only the latency changed; Pulso's wave moves on every sample.
        assert_eq!(regions.len(), if rocio { 2 } else { 1 });
        model.latency_history.push(Some(41.0));
        for region in regions {
            live.invalidate_region(region);
        }
        let mut actions = ScreenActions::default();
        let outcome = live.frame(PointerInput::default(), |ui| {
            build(ui, &mut model, &mut actions)
        });
        assert!(outcome.partial);
        let mut full = Panel::with_appearance(1280, 800, Appearance::CreamBubbles).unwrap();
        frame(&mut full, &mut model, PointerInput::default());
        assert!(
            live.canvas().pixels() == full.canvas().pixels(),
            "rocio {rocio}: region and full repaints differ"
        );
    }
}

#[test]
fn stats_regions_give_way_to_a_full_repaint_when_the_page_changes() {
    let mut model = lens_model(Tab::Stats);
    model.stats = streaming_stats(38.0, 72.0);
    let theme = Theme::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 800.0);
    // Video went away: the «no video» line moves every row.
    let before = std::mem::take(&mut model.stats);
    assert!(stats_live_regions(&theme, bounds, &model, &before).is_none());
    // Another page is open.
    model.stats = before.clone();
    model.tab = tab_index(Tab::Stream);
    assert!(stats_live_regions(&theme, bounds, &model, &before).is_none());
    // Same numbers: only Pulso's wave, nothing on the flat page.
    model.tab = tab_index(Tab::Stats);
    let same = stats_live_regions(&theme, bounds, &model, &before).unwrap();
    assert_eq!(same.len(), 1);
    model.rocio = false;
    let same = stats_live_regions(&theme, bounds, &model, &before).unwrap();
    assert!(same.is_empty());
}

/// The lens's PC screen with three PCs, connected to the first.
fn pc_lens() -> MenuModel {
    let mut model = lens_model(Tab::Connect);
    with_session(&mut model);
    model
}

/// Centers of the PC pills and of the bottom row (default theme):
/// the page starts at (144, 144) and is 992 × 600.
const PILLS_X: f32 = 800.0;
const PILL_Y: [f32; 3] = [226.0, 314.0, 402.0];
const BAR_Y: f32 = 712.0;

#[test]
fn pc_screen_connects_to_a_pill_but_not_to_the_current_or_an_old_pc() {
    let mut model = pc_lens();
    let mut panel = panel();
    frame(&mut panel, &mut model, PointerInput::default());
    let actions = click(&mut panel, &mut model, Point::new(PILLS_X, PILL_Y[0]));
    assert!(actions.connect.is_none(), "already connected to it");
    let actions = click(&mut panel, &mut model, Point::new(PILLS_X, PILL_Y[2]));
    assert!(actions.connect.is_none(), "incompatible version");
    let actions = click(&mut panel, &mut model, Point::new(PILLS_X, PILL_Y[1]));
    let request = actions.connect.expect("the busy PC can be chosen");
    assert_eq!(request.endpoints, model.connect.servers[1].endpoints);
    assert_eq!(request.server_id, Some(model.connect.servers[1].server_id));
}

#[test]
fn pc_screen_bottom_row_toggles_types_and_disconnects() {
    let mut model = pc_lens();
    let mut panel = panel();
    frame(&mut panel, &mut model, PointerInput::default());
    let autoconnect = model.connect.autoconnect;
    let actions = click(&mut panel, &mut model, Point::new(300.0, BAR_Y));
    assert!(actions.autoconnect_changed);
    assert_ne!(model.connect.autoconnect, autoconnect);
    let actions = click(&mut panel, &mut model, Point::new(1026.0, BAR_Y));
    assert!(actions.disconnect);
    // Without a target, the same button reconnects to the remembered PC.
    model.connect.target = None;
    frame(&mut panel, &mut model, PointerInput::default());
    let actions = click(&mut panel, &mut model, Point::new(1026.0, BAR_Y));
    assert_eq!(
        actions.connect.map(|r| r.endpoints),
        model.connect.remembered
    );
    // Manual IP opens the keypad page in the lens too.
    frame(&mut panel, &mut model, PointerInput::default());
    let pc_screen = canvas_hash(panel.canvas());
    click(&mut panel, &mut model, Point::new(794.0, BAR_Y));
    assert_eq!(model.connect.manual.as_deref(), Some(""));
    frame(&mut panel, &mut model, PointerInput::default());
    assert_ne!(canvas_hash(panel.canvas()), pc_screen);
}

#[test]
fn pc_drop_has_no_sub_tabs_and_connection_shows_the_pc_screen() {
    let mut connect = pc_lens();
    let mut connection = pc_lens();
    connection.tab = tab_index(Tab::Connection);
    let (mut a, mut b) = (panel(), panel());
    frame(&mut a, &mut connect, PointerInput::default());
    frame(&mut b, &mut connection, PointerInput::default());
    assert_eq!(canvas_hash(a.canvas()), canvas_hash(b.canvas()));
    assert_eq!(super::super::rocio::Bubble::Pc.tabs(), &[Tab::Connect]);
}

#[test]
fn pulso_waits_for_video_and_then_shows_the_numbers() {
    let mut model = lens_model(Tab::Stats);
    let mut panel = panel();
    frame(&mut panel, &mut model, PointerInput::default());
    let waiting = canvas_hash(panel.canvas());
    with_session(&mut model);
    panel.invalidate();
    frame(&mut panel, &mut model, PointerInput::default());
    assert_ne!(canvas_hash(panel.canvas()), waiting);
    assert_eq!(pulso_figures(&model.stats), ["38", "72", "4.2 ms", "3"]);
    assert_eq!(
        pulso_figures(&StatsView::default()),
        ["-", "-", "-", "0"],
        "Latin-1 dash, not an em dash"
    );
}

#[test]
fn pc_and_pulso_texts_fit_in_every_appearance_and_language() {
    // Pill: 656 wide, its status at most 40 % of it after the ends.
    let pill_inner = 656.0 - 2.0 * 30.0;
    let button = PC_BUTTON - 2.0 * PC_BAR * 0.5 * 0.6;
    let toggle = PC_TOGGLE - 84.0 - 14.0;
    let core = PC_CORE * 0.8;
    // Half of the pairing page's left column (about 240 px).
    let pair_button = 240.0 - 2.0 * CONTROL * 0.5 * 0.6;
    for appearance in snail_ui::Appearance::CLASSIC {
        let mut fonts = snail_ui::Fonts::with_set(appearance.font_category().set()).unwrap();
        let theme = appearance.theme();
        let small = theme.text_style(TextRole::Small);
        let bold_small = snail_ui::TextStyle {
            weight: snail_ui::Weight::Bold,
            ..small
        };
        let strong = theme.text_style(TextRole::BodyStrong);
        let body = theme.text_style(TextRole::Body);
        let dim = theme.text_style(TextRole::Dim);
        for language in LANGUAGES {
            for status in [
                TextId::PcConnectedShort,
                TextId::PcAvailable,
                TextId::ServerBusyShort,
                TextId::ServerIncompatible,
                TextId::StateConnecting,
                TextId::StateRetrying,
                TextId::StateStopped,
                TextId::NotConnected,
                TextId::StateNotPaired,
            ] {
                let text = status.text(language);
                let width = fonts.measure(bold_small, text);
                assert!(
                    width <= pill_inner * 0.4,
                    "{text} in {appearance:?}: {width}"
                );
            }
            // The pairing buttons: two to a row of the page's left
            // column, and one under the core of the PC screen.
            for label in [
                TextId::OtherPcs,
                TextId::Pair,
                TextId::PairAgain,
                TextId::TryAgain,
                TextId::Cancel,
                TextId::Confirm,
            ] {
                let text = label.text(language);
                let width = fonts.measure(strong, text);
                assert!(width <= pair_button, "{text} in {appearance:?}: {width}");
            }
            for label in [TextId::ForgetPc, TextId::ForgetConfirm] {
                let text = label.text(language);
                let width = fonts.measure(strong, text);
                assert!(width <= core, "{text} in {appearance:?}: {width}");
            }
            for label in [TextId::ManualIp, TextId::Connect, TextId::Disconnect] {
                let text = label.text(language);
                let width = fonts.measure(strong, text);
                assert!(width <= button, "{text} in {appearance:?}: {width}");
            }
            let text = TextId::AutoConnect.text(language);
            assert!(
                fonts.measure(body, text) <= toggle,
                "{text} in {appearance:?}"
            );
            for line in [
                TextId::NotConnected,
                TextId::PcConnectedShort,
                TextId::PickAPc,
                TextId::StateConnecting,
                TextId::StateSyncingClock,
            ] {
                let text = line.text(language);
                let width = fonts.measure(bold_small, text);
                assert!(width <= core, "{text} in {appearance:?}: {width}");
            }
            let round_trip = format!("12.5 ms {}", TextId::RoundTripShort.text(language));
            assert!(fonts.measure(bold_small, &round_trip) <= core);
            let p95 = format!(
                "{} · p95 152 ms",
                TextId::LastFortyFiveSeconds.text(language)
            );
            assert!(fonts.measure(dim, &p95) <= 498.0 - 8.0, "{p95}");
        }
    }
}

/// Audio (v0.9) and desktop video (settings 22–23) on top of
/// [`streaming_with_settings`]: what the Imagen and Audio screens show.
fn lens_settings() -> Vec<SettingDescriptor> {
    let u32_range = |minimum, maximum, step| SettingRange::U32 {
        minimum,
        maximum,
        step,
    };
    let entry = |id, value, range| SettingDescriptor {
        id,
        value,
        range,
        apply: SettingApply::Live,
    };
    vec![
        entry(
            SettingId::AUDIO_ENABLED,
            SettingValue::Bool(true),
            SettingRange::Bool,
        ),
        entry(
            SettingId::AUDIO_VOLUME_PERCENT,
            SettingValue::U32(80),
            u32_range(0, 150, 5),
        ),
        entry(
            SettingId::MIC_ENABLED,
            SettingValue::Bool(false),
            SettingRange::Bool,
        ),
        entry(
            SettingId::MIC_GAIN_PERCENT,
            SettingValue::U32(120),
            u32_range(0, 200, 5),
        ),
        entry(
            SettingId::DESKTOP_RESOLUTION,
            SettingValue::Enum(1),
            SettingRange::Enum { options: 4 },
        ),
        entry(
            SettingId::DESKTOP_BITRATE_KBPS,
            SettingValue::U32(20_000),
            u32_range(2_000, 50_000, 1_000),
        ),
        entry(
            SettingId::SHARPNESS_PERCENT,
            SettingValue::U32(40),
            u32_range(0, 100, 5),
        ),
    ]
}

/// The lens on `tab` while streaming, with every setting of
/// [`lens_settings`], a 1440p monitor and three refresh rates.
fn imagen_lens(tab: Tab) -> MenuModel {
    let mut model = desktop_session(Some(81));
    model.rocio = true;
    model.tab = tab_index(tab);
    model.display_refresh = DisplayRefresh::new(90.0, &[72.0, 80.0, 90.0, 120.0]);
    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        snapshot.settings.extend(lens_settings());
    }
    model
}

/// Rows of the Imagen screens on the default theme's lens page, which
/// starts at (144, 144) and is 992 × 600.
fn imagen_rows() -> (Rect, f32, f32, f32) {
    let page = lens_page();
    let preset_stops = page.y + RULE + MODULE_HEAD + READOUT + 24.0;
    let second_row = page.y + RULE + MODULE_HEAD + READOUT + STOP_SCALE + MODULE_GAP;
    let ruler = second_row + RULE + MODULE_HEAD + RULER * 0.5;
    (page, preset_stops, second_row, ruler)
}

#[test]
fn stream_screen_edits_with_stops_rulers_switches_and_selections() {
    let mut panel = panel();
    let mut model = imagen_lens(Tab::Stream);
    frame(&mut panel, &mut model, PointerInput::default());
    let (page, stops, second_row, ruler) = imagen_rows();
    let [left, right, sharpness] = page.columns::<3>(GUTTER);

    // Bitrate: halfway along the ruler (1 to 100 Mbps).
    let track = left.inset_xy(28.0, 0.0);
    click(&mut panel, &mut model, Point::new(track.center().x, ruler));
    let kbps = model.remote.u32(SettingId::BITRATE_KBPS).unwrap();
    assert!((49_000..=52_000).contains(&kbps), "{kbps}");

    // Switches under the rulers.
    let switch_y = second_row + RULE + MODULE_HEAD + RULER + 8.0 + CONTROL * 0.5;
    click(&mut panel, &mut model, Point::new(left.x + 40.0, switch_y));
    assert_eq!(model.remote.bool(SettingId::ABR), Some(false));
    click(&mut panel, &mut model, Point::new(right.x + 40.0, switch_y));
    assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(true));

    // Sharpness: the third ruler of the row (0 to 100 %, in steps of 5).
    let track = sharpness.inset_xy(28.0, 0.0);
    click(&mut panel, &mut model, Point::new(track.center().x, ruler));
    assert_eq!(model.remote.u32(SettingId::SHARPNESS_PERCENT), Some(50));
    click(&mut panel, &mut model, Point::new(track.right(), ruler));
    assert_eq!(model.remote.u32(SettingId::SHARPNESS_PERCENT), Some(100));

    // Codec and resampling.
    let select_y = second_row
        + RULE
        + MODULE_HEAD
        + RULER
        + RULER_SWITCH
        + MODULE_GAP
        + RULE
        + MODULE_HEAD
        + CONTROL * 0.5;
    let codec_cell = (CODEC_W - 8.0) / 3.0;
    let hevc = Point::new(page.x + 4.0 + codec_cell * 2.5, select_y);
    click(&mut panel, &mut model, hevc);
    assert_eq!(model.remote.choice(SettingId::CODEC), Some(2));
    // Resampling: only «Normal» with a PC that announces fewer than 5.
    let resample_x = page.x + CODEC_W + GUTTER;
    let resample_w = page.w - CODEC_W - GUTTER - 8.0;
    let lanczos = Point::new(resample_x + 60.0, select_y);
    click(&mut panel, &mut model, lanczos);
    assert_eq!(
        model.remote.choice(SettingId::RESAMPLE),
        Some(1),
        "an old filter already shows as «Normal»"
    );
    let hsaa = Point::new(resample_x + 4.0 + resample_w * 0.875, select_y);
    click(&mut panel, &mut model, hsaa);
    assert_eq!(model.remote.choice(SettingId::RESAMPLE), Some(1));

    if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
        if let Some(entry) = snapshot
            .settings
            .iter_mut()
            .find(|entry| entry.id == SettingId::RESAMPLE)
        {
            entry.range = SettingRange::Enum { options: 5 };
        }
    }
    frame(&mut panel, &mut model, PointerInput::default());
    click(&mut panel, &mut model, hsaa);
    assert_eq!(model.remote.choice(SettingId::RESAMPLE), Some(4));
    click(&mut panel, &mut model, lanczos);
    assert_eq!(model.remote.choice(SettingId::RESAMPLE), Some(0));

    // «Low» is the first stop: width, height and bitrate change.
    let low = Point::new(page.x + page.w / 10.0, stops);
    click(&mut panel, &mut model, low);
    assert_eq!(model.remote.preset(), Some(0));
    assert_eq!(model.remote.u32(SettingId::EYE_WIDTH), Some(1_280));
    assert_eq!(model.remote.bool(SettingId::AUTO_DRS), Some(true));
}

/// Nothing of the Stream screen is painted below its page: the status
/// line is the last row, and under it the lens plate is bare. The
/// sharpness ruler once overflowed the page, drawing its ticks over the
/// status line and under the plate.
#[test]
fn stream_screen_with_sharpness_stays_inside_the_lens() {
    for language in [0, 1] {
        for (auto_drs, resample) in [(false, 0), (true, 4)] {
            let mut panel = panel();
            let mut model = imagen_lens(Tab::Stream);
            model.language = LANGUAGES[language];
            panel.set_language(model.ui_language());
            if let Some(snapshot) = model.remote.settings.snapshot.as_mut() {
                for entry in snapshot.settings.iter_mut() {
                    if entry.id == SettingId::RESAMPLE {
                        entry.range = SettingRange::Enum { options: 5 };
                    }
                }
            }
            model
                .remote
                .edit(SettingId::AUTO_DRS, SettingValue::Bool(auto_drs));
            model
                .remote
                .edit(SettingId::RESAMPLE, SettingValue::Enum(resample));
            frame(&mut panel, &mut model, PointerInput::default());
            assert!(model.remote.u32(SettingId::SHARPNESS_PERCENT).is_some());

            let page = lens_page();
            let canvas = panel.canvas();
            let (x0, x1) = (page.x as u32 + 8, page.right() as u32 - 8);
            // Bare plate between the page and the plate's edge, bare
            // game view under the plate.
            let strips = [
                (page.bottom() as u32 + 1, LENS_PX.bottom() as u32 - 2),
                (LENS_PX.bottom() as u32 + 2, canvas.bounds().bottom() as u32),
            ];
            for (top, bottom) in strips {
                let bare = canvas.pixel(x0, top);
                for y in top..bottom {
                    for x in x0..x1 {
                        assert_eq!(
                            canvas.pixel(x, y),
                            bare,
                            "language {language}, auto-DRS {auto_drs}: ink at ({x}, {y}) \
                             below the page, which ends at {}",
                            page.bottom()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn display_screen_picks_the_rate_the_optics_and_the_desktop_video() {
    let mut panel = panel();
    let mut model = imagen_lens(Tab::Display);
    frame(&mut panel, &mut model, PointerInput::default());
    let (page, stops, second_row, ruler) = imagen_rows();
    let [left, right] = page.columns::<2>(GUTTER);

    // 72, 80, 90, 120: the last stop.
    let stop = left.w / 4.0;
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(left.x + stop * 3.5, stops),
    );
    assert_eq!(actions.refresh_hz, Some(120.0));

    // The optics sit level with the big figure; «on reopen» appears.
    let before = model.optics;
    frame(&mut panel, &mut model, PointerInput::default());
    let unchanged = canvas_hash(panel.canvas());
    let other = 1 - before;
    let cell = (right.w - 8.0) / 2.0;
    let optics_y = page.y + RULE + MODULE_HEAD + READOUT * 0.5;
    let point = Point::new(right.x + 4.0 + cell * (other as f32 + 0.5), optics_y);
    let actions = click(&mut panel, &mut model, point);
    assert!(actions.optics_changed);
    assert_eq!(model.optics, other);
    frame(&mut panel, &mut model, PointerInput::default());
    assert_ne!(canvas_hash(panel.canvas()), unchanged);

    // 720p is the third bar; the desktop bitrate ruler starts at 2.
    let bar = (left.w - 3.0 * 14.0) / 4.0;
    let bars_y = second_row + RULE + MODULE_HEAD + DESKTOP_BARS * 0.6;
    let seven_twenty = Point::new(left.x + (bar + 14.0) * 2.0 + bar * 0.5, bars_y);
    click(&mut panel, &mut model, seven_twenty);
    assert_eq!(model.remote.choice(SettingId::DESKTOP_RESOLUTION), Some(2));
    let low = Point::new(right.x + 28.0, ruler);
    click(&mut panel, &mut model, low);
    assert_eq!(
        model.remote.u32(SettingId::DESKTOP_BITRATE_KBPS),
        Some(2_000)
    );
}

#[test]
fn audio_screen_fills_a_drop_and_switches_but_a_drained_drop_does_not_move() {
    let mut panel = panel();
    let mut model = imagen_lens(Tab::Audio);
    frame(&mut panel, &mut model, PointerInput::default());
    let page = lens_page();
    let mut area = page;
    area.take_bottom(NOTICE_LINE);
    let [left, right] = area.columns::<2>(GUTTER);
    let mut column = left;
    column.take_top(LEVEL_CAPTION + 12.0);
    column.take_bottom(CONTROL + 12.0);
    let diameter = column.w.min(column.h).min(LEVEL_DROP);
    let bottom = column.center().y + diameter * 0.5;

    // Three quarters up the drop of 0-150 %.
    let point = Point::new(left.center().x, bottom - diameter * 0.75);
    click(&mut panel, &mut model, point);
    let volume = model.remote.u32(SettingId::AUDIO_VOLUME_PERCENT).unwrap();
    assert!((110..=115).contains(&volume), "{volume}");
    // The microphone is off: its drop is drained and ignores drags.
    let point = Point::new(right.center().x, bottom - diameter * 0.25);
    click(&mut panel, &mut model, point);
    assert_eq!(model.remote.u32(SettingId::MIC_GAIN_PERCENT), Some(120));

    let switch_y = area.bottom() - CONTROL * 0.5;
    let channel = |column: Rect| column.center().x - LEVEL_SWITCH * 0.5 + 40.0;
    click(&mut panel, &mut model, Point::new(channel(left), switch_y));
    assert_eq!(model.remote.bool(SettingId::AUDIO_ENABLED), Some(false));
    click(&mut panel, &mut model, Point::new(channel(right), switch_y));
    assert_eq!(model.remote.bool(SettingId::MIC_ENABLED), Some(true));
    click(&mut panel, &mut model, point);
    let gain = model.remote.u32(SettingId::MIC_GAIN_PERCENT).unwrap();
    assert!((45..=55).contains(&gain), "{gain}");
}

#[test]
fn imagen_and_audio_say_why_without_the_pcs_settings() {
    for tab in [Tab::Stream, Tab::Audio] {
        let mut panel = panel();
        let mut model = lens_model(tab);
        frame(&mut panel, &mut model, PointerInput::default());
        let (page, stops, ..) = imagen_rows();
        click_grid_does_nothing(&mut panel, &mut model, page, stops);
        assert!(model.remote.take_edits().is_empty(), "{tab:?}");
    }
    // Pantalla keeps the headset's own settings without a PC.
    let mut panel = panel();
    let mut model = lens_model(Tab::Display);
    model.display_refresh = DisplayRefresh::new(72.0, &[72.0, 90.0]);
    let (page, stops, ..) = imagen_rows();
    let [left, _] = page.columns::<2>(GUTTER);
    frame(&mut panel, &mut model, PointerInput::default());
    let actions = click(
        &mut panel,
        &mut model,
        Point::new(left.x + left.w * 0.75, stops),
    );
    assert_eq!(actions.refresh_hz, Some(90.0));
}

fn click_grid_does_nothing(panel: &mut Panel, model: &mut MenuModel, page: Rect, y: f32) {
    let mut x = page.x + 20.0;
    while x < page.right() {
        let actions = click(panel, model, Point::new(x, y));
        assert!(actions.refresh_hz.is_none() && !actions.optics_changed);
        x += 60.0;
    }
}

#[test]
fn imagen_and_audio_texts_fit_in_every_appearance_and_language() {
    let page = lens_page();
    let column = (page.w - GUTTER) / 2.0;
    let codec_cell = (CODEC_W - 8.0) / 4.0 - 24.0;
    let resample_cell = (page.w - CODEC_W - GUTTER - 8.0) / 2.0 - 24.0;
    let optics_cell = (column - 8.0) / 2.0 - 24.0;
    let stop = page.w / 5.0 - 12.0;
    let toggle = 84.0 + 14.0;
    for appearance in snail_ui::Appearance::CLASSIC {
        let mut fonts = snail_ui::Fonts::with_set(appearance.font_category().set()).unwrap();
        let theme = appearance.theme();
        let eyebrow = theme.text_style(TextRole::Eyebrow);
        let small = theme.text_style(TextRole::Small);
        let value = theme.text_style(TextRole::Value);
        let strong = theme.text_style(TextRole::BodyStrong);
        let body = theme.text_style(TextRole::Body);
        let dim = theme.text_style(TextRole::Dim);
        let hero = theme.text_style(TextRole::Hero).tabular();
        for language in LANGUAGES {
            let tr = |id: TextId| id.text(language);
            let mut fits = |style, text: &str, room: f32| {
                let width = fonts.measure(style, text);
                assert!(width <= room, "{text} in {appearance:?}: {width} > {room}");
                width
            };
            // Module titles with the note or the readout beside them.
            for (title, note, room) in [
                (TextId::Codec, TextId::OnServerRestart, CODEC_W),
                (TextId::Codec, TextId::RestartsStream, CODEC_W),
                (TextId::Optics, TextId::OnReopen, column),
                (
                    TextId::QualityPreset,
                    TextId::AutoDrsMayLowerQuality,
                    page.w,
                ),
            ] {
                let used = fits(eyebrow, tr(title), room);
                fits(small, tr(note), room - used - 12.0 - 20.0);
            }
            for (title, readout) in [
                (TextId::Bitrate, "200 Mbps".to_owned()),
                (
                    TextId::RenderScale,
                    format!("{} 50-200 %", tr(TextId::Auto)),
                ),
                (TextId::DesktopBitrate, "50 Mbps".to_owned()),
                (TextId::DesktopResolution, String::new()),
            ] {
                let used = fits(value, &readout, column * 0.5);
                fits(eyebrow, tr(title), column - used - 12.0);
            }
            for name in ["Auto", "H.264", "HEVC", "AV1"] {
                fits(strong, name, codec_cell);
            }
            for name in RESAMPLE_NAMES {
                fits(strong, name, resample_cell);
            }
            for name in [TextId::OpticsNominal, TextId::OpticsHeadset] {
                fits(strong, tr(name), optics_cell);
            }
            for name in PRESETS
                .iter()
                .map(|preset| preset.name)
                .chain([TextId::PresetCustom])
            {
                fits(strong, tr(name), stop);
            }
            for label in [TextId::AdaptiveBitrate, TextId::AutoDrs] {
                fits(body, tr(label), column - toggle);
            }
            for label in [TextId::Audio, TextId::Microphone] {
                fits(body, tr(label), LEVEL_SWITCH - toggle);
            }
            for caption in [TextId::WhatYouHear, TextId::WhatYouSay] {
                fits(strong, tr(caption), column);
            }
            fits(hero, "150 %", LEVEL_DROP * 0.6);
            fits(dim, tr(TextId::DesktopVideoHint), page.w);
            fits(small, tr(TextId::ChangeStale), page.w - 20.0);
        }
    }
}

#[test]
fn tracking_v1_hides_body_tab_and_redirects_from_body() {
    use super::super::rocio::Bubble;
    assert_eq!(Bubble::Settings.visible_tabs(true).len(), 3);
    assert_eq!(
        Bubble::Settings.visible_tabs(false),
        &[Tab::General, Tab::Brightness]
    );
    let mut model = MenuModel {
        tab: tab_index(Tab::Body),
        ..model(MenuStatus::NotConfigured)
    };
    model.remote.settings.tracking.available = true;
    frame(&mut panel(), &mut model, PointerInput::default());
    assert_eq!(model.current_tab(), Tab::General);
}

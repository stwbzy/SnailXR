//! The UX-9 menu: a sidebar of tabs (Connect, Stream, Display, Stats,
//! Connection, General) and one page per tab.
//!
//! Pages follow the two-pass contract of `snail_ui::Panel`: they describe
//! the screen from [`MenuModel`], write edits straight into it during the
//! interact pass and report everything else in [`ScreenActions`].

use snail_protocol::{SettingApply, SettingId, SettingRange, SettingValue};
use snail_ui::{
    Align, ClusterDrop, Color, Language, ListItem, Pill, Rect, RulerScale, TextId, TextRole, Theme,
    ToastKind, Ui, FIELD_ROW, LATENCY_WINDOW, MODULE_HEAD, RULE, RULER, STOP_SCALE,
};

use super::model::{
    parse_manual_ip, resample_choice, ConnectRequest, MenuModel, PairingModel, RemoteAvailability,
    ScreenActions, StatsView, Tab, LANGUAGES, PRESETS, RESAMPLE_VALUES,
};
use super::rocio::{Bubble, LENS_PX};
use crate::connection::{ConnectionIssue, ConnectionPhase, ConnectionStatus};
use crate::pairing::{PairingCommand, PairingError, PairingPhase};
use crate::settings::{Brightness, MenuHold};
use snail_pairing::PairingCode;

/// Names of [`RESAMPLE_VALUES`]; a PC without HSAA leaves only the first.
const RESAMPLE_NAMES: [&str; 2] = ["Normal", "HSAA"];

/// What the connection card shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MenuStatus {
    /// The network worker could not start: the app runs without networking.
    NotConfigured,
    /// The settings file was rejected at startup (defaults in use).
    SettingsRejected,
    Connection(ConnectionStatus),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Good,
    Neutral,
    Warning,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Message {
    Text(TextId),
    /// Untranslated detail from the network worker.
    Raw(String),
}

/// Status card content, independent of drawing (tested on its own).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StatusView {
    pub title: TextId,
    pub tone: Tone,
    pub server: Option<String>,
    pub protocol: Option<(u16, u16)>,
    /// The worker keeps retrying after a failure.
    pub retrying: bool,
    pub notice: Option<(ToastKind, Message)>,
}

fn issue_message(issue: &ConnectionIssue) -> Message {
    Message::Text(match issue {
        ConnectionIssue::ServerNotRunning => TextId::IssueServerNotRunning,
        ConnectionIssue::ServerUnreachable => TextId::IssueServerUnreachable,
        ConnectionIssue::ServerNotResponding => TextId::IssueServerNotResponding,
        ConnectionIssue::ServerRejectedVersion { .. }
        | ConnectionIssue::ServerProtocolUnsupported { .. }
        | ConnectionIssue::IncompatibleServer => TextId::IssueProtocolUnsupported,
        ConnectionIssue::ConnectionLost => TextId::IssueConnectionLost,
        ConnectionIssue::ServerClosedSession => TextId::IssueServerClosedSession,
        ConnectionIssue::Other(detail) => return Message::Raw(detail.clone()),
    })
}

pub(crate) fn describe(status: &MenuStatus) -> StatusView {
    let status = match status {
        MenuStatus::NotConfigured => {
            return StatusView {
                title: TextId::NotConnected,
                tone: Tone::Neutral,
                server: None,
                protocol: None,
                retrying: false,
                notice: None,
            }
        }
        MenuStatus::SettingsRejected => {
            return StatusView {
                title: TextId::NotConnected,
                tone: Tone::Warning,
                server: None,
                protocol: None,
                retrying: false,
                notice: Some((ToastKind::Error, Message::Text(TextId::SettingsUnreadable))),
            }
        }
        MenuStatus::Connection(status) => status,
    };
    let established = matches!(
        status.phase,
        ConnectionPhase::SyncingClock
            | ConnectionPhase::WaitingForStream
            | ConnectionPhase::Streaming
    );
    let failing = !established && status.issue.is_some();
    let (title, tone) = match status.phase {
        ConnectionPhase::Connecting | ConnectionPhase::Retrying if failing => {
            (TextId::StateCannotConnect, Tone::Warning)
        }
        ConnectionPhase::Connecting | ConnectionPhase::Retrying => {
            (TextId::StateConnecting, Tone::Neutral)
        }
        ConnectionPhase::AwaitingPairing => (TextId::StateNotPaired, Tone::Warning),
        ConnectionPhase::SyncingClock => (TextId::StateSyncingClock, Tone::Neutral),
        ConnectionPhase::WaitingForStream => (TextId::StateWaitingForStream, Tone::Neutral),
        ConnectionPhase::Streaming => (TextId::StateStreaming, Tone::Good),
        ConnectionPhase::Idle => (TextId::NotConnected, Tone::Neutral),
        ConnectionPhase::Stopped => (TextId::StateStopped, Tone::Neutral),
    };
    let notice = if status.phase == ConnectionPhase::AwaitingPairing {
        Some((ToastKind::Info, Message::Text(TextId::PairHint)))
    } else if failing {
        status
            .issue
            .as_ref()
            .map(|issue| (ToastKind::Warning, issue_message(issue)))
    } else if established && status.compatibility_mode {
        Some((
            ToastKind::Warning,
            Message::Text(TextId::StateCompatibilityMode),
        ))
    } else if status.phase == ConnectionPhase::Idle {
        Some((ToastKind::Info, Message::Text(TextId::NoServerHint)))
    } else {
        None
    };
    StatusView {
        title,
        tone,
        server: status.server.map(|server| server.to_string()),
        protocol: established
            .then_some(status.negotiated)
            .flatten()
            .map(|version| (version.major, version.minor)),
        retrying: failing,
        notice,
    }
}

fn tone_color(ui: &Ui<'_>, tone: Tone) -> Color {
    let theme = ui.theme();
    match tone {
        Tone::Good => theme.accent,
        Tone::Neutral => theme.text,
        Tone::Warning => theme.warning,
    }
}

const HEADER: f32 = 64.0;
const FOOTER: f32 = 36.0;
const SIDEBAR: f32 = 240.0;
const LABEL: f32 = 36.0;
const CONTROL: f32 = 56.0;
const SLIDER: f32 = 84.0;
/// Height of the Manual IP keypad (four rows).
const KEYPAD: f32 = 4.0 * 104.0;

/// Builds the whole screen.
pub(crate) fn build(ui: &mut Ui<'_>, model: &mut MenuModel, actions: &mut ScreenActions) {
    if model.arpa.is_some() {
        return super::arpa::build(ui, model, actions);
    }
    if model.remote.settings.tracking.available && model.current_tab() == Tab::Body {
        model.tab = tab_index(Tab::General);
        actions.tab_changed = true;
    }
    if model.rocio {
        build_lens(ui, model, actions);
        return;
    }
    let theme = *ui.theme();
    ui.background();
    let mut area = ui.bounds().inset(theme.padding);

    let mut header = area.take_top(HEADER);
    let close = header.take_right(HEADER);
    header.take_right(theme.gap);
    ui.label(
        header,
        TextRole::Title,
        Align::Start,
        ui.tr(TextId::AppTitle),
    );
    actions.close |= ui.close_button("close", close).clicked;
    area.take_top(theme.gap * 2.0);

    let footer = area.take_bottom(FOOTER);
    area.take_bottom(theme.gap);
    ui.label(
        footer,
        TextRole::Dim,
        Align::Start,
        ui.tr(TextId::HoldStickToToggle),
    );
    let version = format!("{} {}", ui.tr(TextId::Version), env!("CARGO_PKG_VERSION"));
    ui.label(footer, TextRole::Dim, Align::End, &version);

    let sidebar = area.take_left(SIDEBAR);
    // Brightness is a lens sub-tab only; the flat panel shows it on General.
    // Body moves into the side Tracking bubble when `TRACKING_V1` is active.
    let show_body = !model.remote.settings.tracking.available;
    let sidebar_tabs: Vec<Tab> = Tab::ALL[..Tab::SIDEBAR]
        .iter()
        .copied()
        .filter(|tab| show_body || *tab != Tab::Body)
        .collect();
    let labels: Vec<&str> = sidebar_tabs.iter().map(|tab| ui.tr(tab.label())).collect();
    let active_tab = if model.current_tab() == Tab::Brightness {
        Tab::General
    } else {
        model.current_tab()
    };
    let mut row = sidebar_tabs
        .iter()
        .position(|tab| *tab == active_tab)
        .unwrap_or(0);
    if ui.tabs("tabs", sidebar, &labels, &mut row).changed {
        model.tab = tab_index(sidebar_tabs[row]);
        actions.tab_changed = true;
        model.connect.manual = None;
    }
    let area = page_area(&theme, false, ui.bounds());
    page(ui, area, model, actions);
}

/// Where the page of the current tab goes: right of the sidebar in the
/// flat panel, under the common header in the lens. Shared by [`build`]
/// and the live regions, so both agree.
fn page_area(theme: &Theme, rocio: bool, bounds: Rect) -> Rect {
    if rocio {
        let mut area = LENS_PX.inset(theme.padding);
        area.take_top(LENS_HEADER);
        area.take_top(theme.gap);
        return area;
    }
    let mut area = bounds.inset(theme.padding);
    area.take_top(HEADER);
    area.take_top(theme.gap * 2.0);
    area.take_bottom(FOOTER);
    area.take_bottom(theme.gap);
    area.take_left(SIDEBAR);
    area.take_left(theme.padding);
    area
}

/// Height of the lens header: the title line and the status sentence.
const LENS_HEADER: f32 = 76.0;
/// Title line of the lens header.
const LENS_TITLE_LINE: f32 = 44.0;
/// Diameter of the lens close button.
const LENS_CLOSE: f32 = 60.0;
/// Width and height of the sub-tabs, right of the title.
const LENS_TABS_W: f32 = 320.0;
const LENS_TABS_H: f32 = 56.0;

/// The «Rocío» lens (BUB-6): the screen of the active drop on a plate over
/// [`LENS_PX`], under the common header (HUD-2).
fn build_lens(ui: &mut Ui<'_>, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    // The plan's 92 % plate: the game shows a little through the lens.
    ui.plate(LENS_PX, theme.background.with_alpha(235));
    let header = Rect::new(
        LENS_PX.x + theme.padding,
        LENS_PX.y + theme.padding,
        LENS_PX.w - theme.padding * 2.0,
        LENS_HEADER,
    );
    lens_header(ui, header, model, actions);
    let area = page_area(&theme, true, ui.bounds());
    if actions.tab_changed {
        // The page of the other sub-tab fades in (HUD-9).
        ui.cross_fade(area, theme.background.with_alpha(235));
    }
    page(ui, area, model, actions);
}

/// The header every lens screen shares: the drop's name, the connection as
/// a sentence under it, the sub-tabs when the drop groups two tabs, and
/// close. Recentering lives on the watch («Monitor»), not here.
fn lens_header(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut header = rect;
    let close = header.take_right(LENS_CLOSE);
    let close = Rect::new(
        close.x,
        close.center().y - LENS_CLOSE * 0.5,
        LENS_CLOSE,
        LENS_CLOSE,
    );
    actions.close |= ui.close_button("close", close).clicked;
    header.take_right(theme.gap * 2.0);

    let bubble = Bubble::of_tab(model.current_tab());
    let tabs = bubble.visible_tabs(!model.remote.settings.tracking.available);
    if tabs.len() > 1 {
        let slot = header.take_right(LENS_TABS_W.min(header.w * 0.5));
        header.take_right(theme.gap * 2.0);
        let segments = Rect::new(
            slot.x,
            slot.center().y - LENS_TABS_H * 0.5,
            slot.w,
            LENS_TABS_H,
        );
        let labels: Vec<&str> = tabs.iter().map(|tab| ui.tr(tab.label())).collect();
        // One widget per drop: another drop's tabs start at rest.
        let key = format!("lens_tabs_{}", bubble.index());
        let mut selected = tabs
            .iter()
            .position(|tab| *tab == model.current_tab())
            .unwrap_or(0);
        if ui
            .liquid_select(&key, segments, &labels, &mut selected)
            .changed
        {
            model.tab = tab_index(tabs[selected]);
            actions.tab_changed = true;
            model.connect.manual = None;
        }
    }
    let title = header.take_top(LENS_TITLE_LINE);
    ui.label(title, TextRole::Title, Align::Start, ui.tr(bubble.label()));
    let (tone, sentence) = status_sentence(ui, model);
    ui.status_line(header, tone, &sentence);
}

/// The connection in one line for the lens header («Transmitiendo · ESTUDIO»)
/// and the color of its dot: the accent only while streaming.
fn status_sentence(ui: &Ui<'_>, model: &MenuModel) -> (Color, String) {
    let theme = ui.theme();
    let view = describe(&model.status);
    let tone = match view.tone {
        Tone::Good => theme.accent_ink,
        Tone::Neutral => theme.text_dim,
        Tone::Warning => theme.warning,
    };
    // The long «Connected. Waiting for…» belongs to the PC screen.
    let state = match view.title {
        TextId::StateWaitingForStream => ui.tr(TextId::StateWaitingShort),
        title => ui.tr(title),
    };
    let sentence = match model.connect.target {
        Some(endpoints) => {
            let pc = model
                .connect
                .name_of(endpoints)
                .map(str::to_owned)
                .unwrap_or_else(|| endpoints.control.ip().to_string());
            format!("{state} · {pc}")
        }
        None => state.to_owned(),
    };
    (tone, sentence)
}

pub(crate) fn tab_index(tab: Tab) -> usize {
    Tab::ALL.iter().position(|other| *other == tab).unwrap_or(0)
}

/// The page of the current tab in `area`.
fn page(ui: &mut Ui<'_>, area: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    // A PC waiting to be paired takes the place of the connection pages.
    let connection_page_open = match model.current_tab() {
        Tab::Connect => true,
        Tab::Connection => model.rocio,
        _ => false,
    };
    if connection_page_open && model.connect.manual.is_none() && model.pairing.page_open() {
        return ui.scope("pairing", |ui| pairing_page(ui, area, model, actions));
    }
    if model.rocio {
        // The lens merges Connect and Connection into the PC screen and
        // shows Stats as Pulso (HUD-6); the flat panel keeps its pages.
        match model.current_tab() {
            Tab::Connect | Tab::Connection if model.connect.manual.is_none() => {
                return ui.scope("pc", |ui| pc_screen(ui, area, model, actions));
            }
            Tab::Connection => {
                return ui.scope("connect", |ui| connect_page(ui, area, model, actions));
            }
            Tab::Stats => return pulso_screen(ui, area, model),
            // Imagen speaks Instrumento, Audio is two level drops (HUD-7).
            Tab::Stream => return ui.scope("stream", |ui| stream_screen(ui, area, model)),
            Tab::Display => {
                return ui.scope("display", |ui| display_screen(ui, area, model, actions));
            }
            Tab::Audio => return ui.scope("audio", |ui| audio_screen(ui, area, model)),
            // Settings in Gota: appearance drops and rows (HUD-8).
            Tab::General => {
                return ui.scope("general", |ui| settings_screen(ui, area, model, actions));
            }
            Tab::Brightness => {
                return ui.scope("brightness", |ui| {
                    brightness_screen(ui, area, model, actions)
                });
            }
            _ => {}
        }
    }
    match model.current_tab() {
        Tab::Connect => ui.scope("connect", |ui| connect_page(ui, area, model, actions)),
        Tab::Stream => ui.scope("stream", |ui| stream_page(ui, area, model)),
        Tab::Audio => ui.scope("audio", |ui| audio_page(ui, area, model)),
        Tab::Display => ui.scope("display", |ui| display_page(ui, area, model, actions)),
        Tab::Desktop => ui.scope("desktop", |ui| desktop_page(ui, area, model, actions)),
        Tab::Body => ui.scope("body", |ui| body_page(ui, area, model, actions)),
        Tab::Stats => stats_page(ui, area, model),
        Tab::Connection => connection_page(ui, area, &model.status),
        Tab::General | Tab::Brightness => {
            ui.scope("general", |ui| general_page(ui, area, model, actions))
        }
    }
}

fn message_text(ui: &Ui<'_>, message: &Message) -> String {
    match message {
        Message::Text(id) => ui.tr(*id).to_owned(),
        Message::Raw(text) => text.clone(),
    }
}

/// Label on the left of `rect` and a dim hint on the right.
fn heading(ui: &mut Ui<'_>, rect: Rect, label: TextId, hint: Option<TextId>) {
    ui.label(rect, TextRole::Body, Align::Start, ui.tr(label));
    if let Some(hint) = hint {
        ui.label(rect, TextRole::Dim, Align::End, ui.tr(hint));
    }
}

fn apply_hint(apply: Option<SettingApply>) -> Option<TextId> {
    match apply? {
        SettingApply::RestartsStream => Some(TextId::RestartsStream),
        SettingApply::NextLaunch => Some(TextId::AppliesNextServerStart),
        SettingApply::Live | SettingApply::ClientOnly => None,
    }
}

// ---------------------------------------------------------------- Connect

fn connect_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    if model.connect.manual.is_some() {
        manual_ip_page(ui, rect, model, actions);
        return;
    }
    let theme = *ui.theme();
    let mut area = rect;
    let mut left = area.take_left(((area.w - theme.padding) * 0.55).round());
    area.take_left(theme.padding);

    let title = left.take_top(LABEL + 4.0);
    ui.label(
        title,
        TextRole::BodyStrong,
        Align::Start,
        ui.tr(TextId::PcsOnNetwork),
    );
    left.take_top(theme.gap);
    if model.connect.servers.is_empty() {
        ui.card(left);
        let mut inner = left.inset(theme.padding);
        let searching = inner.take_top(LABEL + 8.0);
        ui.label(
            searching,
            TextRole::Body,
            Align::Start,
            ui.tr(TextId::StateSearching),
        );
        ui.paragraph(inner, TextRole::Dim, ui.tr(TextId::NoPcsFound));
    } else {
        let subtitles: Vec<String> = model
            .connect
            .servers
            .iter()
            .map(|server| {
                let state = match server.protocol {
                    None => ui.tr(TextId::ServerIncompatible).to_owned(),
                    Some(_) if server.busy => ui.tr(TextId::ServerBusy).to_owned(),
                    Some(version) => format!(
                        "{} {}.{}",
                        ui.tr(TextId::Protocol),
                        version.major,
                        version.minor
                    ),
                };
                format!("{} · {state}", server.endpoints.control.ip())
            })
            .collect();
        let items: Vec<ListItem<'_>> = model
            .connect
            .servers
            .iter()
            .zip(&subtitles)
            .map(|(server, subtitle)| ListItem {
                title: &server.name,
                subtitle: Some(subtitle),
            })
            .collect();
        let mut selected = model
            .connect
            .servers
            .iter()
            .position(|server| Some(server.endpoints) == model.connect.target);
        if ui.list("servers", left, &items, &mut selected).changed {
            // A PC without a common protocol cannot be connected to.
            let chosen = selected.and_then(|index| model.connect.servers.get(index));
            if let Some(server) = chosen.filter(|server| server.protocol.is_some()) {
                actions.connect = Some(ConnectRequest {
                    endpoints: server.endpoints,
                    server_id: Some(server.server_id),
                });
            }
        }
    }

    current_pc_card(ui, area, model, actions);
}

fn current_pc_card(
    ui: &mut Ui<'_>,
    rect: Rect,
    model: &mut MenuModel,
    actions: &mut ScreenActions,
) {
    let theme = *ui.theme();
    ui.card(rect);
    let mut inner = rect.inset(theme.padding);
    let view = describe(&model.status);
    let heading_rect = inner.take_top(LABEL);
    ui.label(
        heading_rect,
        TextRole::Dim,
        Align::Start,
        ui.tr(TextId::CurrentPc),
    );
    let title = inner.take_top(48.0);
    let color = tone_color(ui, view.tone);
    ui.label_colored(title, TextRole::BodyStrong, color, ui.tr(view.title));
    if let Some(endpoints) = model.connect.target.or(model.connect.remembered) {
        let line = inner.take_top(LABEL);
        let address = endpoints.control.ip().to_string();
        let text = match model.connect.name_of(endpoints) {
            Some(name) => format!("{name} · {address}"),
            None => address,
        };
        ui.label(line, TextRole::Body, Align::Start, &text);
    }

    let toggle = inner.take_bottom(theme.row_height);
    actions.autoconnect_changed |= ui
        .toggle(
            "autoconnect",
            toggle,
            ui.tr(TextId::AutoConnect),
            &mut model.connect.autoconnect,
        )
        .changed;
    inner.take_bottom(theme.gap);
    let manual = inner.take_bottom(CONTROL);
    if ui.button("manual", manual, ui.tr(TextId::ManualIp)).clicked {
        model.connect.manual = Some(String::new());
        model.connect.manual_invalid = false;
    }
    inner.take_bottom(theme.gap);
    let main = inner.take_bottom(CONTROL);
    if model.connect.target.is_some() {
        actions.disconnect |= ui
            .button("disconnect", main, ui.tr(TextId::Disconnect))
            .clicked;
    } else if let Some(remembered) = model.connect.remembered {
        if ui
            .primary_button("reconnect", main, ui.tr(TextId::Connect))
            .clicked
        {
            actions.connect = Some(ConnectRequest {
                endpoints: remembered,
                server_id: model.connect.remembered_id,
            });
        }
    }
    inner.take_bottom(theme.gap);
    if model.pairing.view.phase.needs_attention() {
        let pair = inner.take_bottom(CONTROL);
        if ui
            .primary_button("pair_page", pair, ui.tr(TextId::Pair))
            .clicked
        {
            model.pairing.dismissed = false;
        }
        inner.take_bottom(theme.gap);
    } else if model.pairing.view.stored {
        let button = inner.take_bottom(CONTROL);
        let label = ui.tr(forget_label(&model.pairing));
        if ui.button("forget", button, label).clicked {
            press_forget(&mut model.pairing, actions);
        }
        let line = inner.take_bottom(LABEL);
        ui.label(
            line,
            TextRole::Dim,
            Align::Start,
            ui.tr(TextId::PairedWithPc),
        );
        inner.take_bottom(theme.gap);
    }
    if let Some((kind, message)) = &view.notice {
        let notice = inner.take_bottom(inner.h.min(96.0));
        let text = message_text(ui, message);
        ui.notice(notice, *kind, &text);
    }
}

fn manual_ip_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut area = rect;
    let mut left = area.take_left(((area.w - theme.padding) * 0.5).round());
    area.take_left(theme.padding);
    let invalid = model.connect.manual_invalid;
    let Some(text) = model.connect.manual.as_mut() else {
        return;
    };

    let title = left.take_top(LABEL + 4.0);
    ui.label(
        title,
        TextRole::BodyStrong,
        Align::Start,
        ui.tr(TextId::EnterIp),
    );
    left.take_top(theme.gap);
    let field = left.take_top(72.0);
    ui.card(field);
    let (shown, role) = if text.is_empty() {
        ("0.0.0.0", TextRole::Dim)
    } else {
        (text.as_str(), TextRole::Title)
    };
    ui.label(
        field.inset_xy(theme.padding, 0.0),
        role,
        Align::Start,
        shown,
    );
    left.take_top(theme.gap);
    if invalid {
        let notice = left.take_top(64.0);
        ui.notice(notice, ToastKind::Warning, ui.tr(TextId::InvalidIp));
    }

    let [cancel, connect] = left.take_bottom(CONTROL).columns::<2>(theme.gap);
    let mut close = ui.button("cancel", cancel, ui.tr(TextId::Cancel)).clicked;
    let mut now_invalid = invalid;
    if ui
        .primary_button("connect", connect, ui.tr(TextId::Connect))
        .clicked
    {
        match parse_manual_ip(text) {
            Some(endpoints) => {
                actions.connect = Some(ConnectRequest {
                    endpoints,
                    server_id: None,
                });
                close = true;
            }
            None => now_invalid = true,
        }
    }

    let keypad = Rect::new(area.x, area.y, area.w, area.h.min(KEYPAD));
    if ui.keypad("keypad", keypad, text, 15).changed {
        now_invalid = false;
    }
    model.connect.manual_invalid = now_invalid;
    if close {
        model.connect.manual = None;
    }
}

// ---------------------------------------------------------------- Pairing

/// Digits of a pairing code.
const CODE_DIGITS: usize = snail_pairing::CODE_LEN;
/// Height of the boxes showing the typed code.
const CODE_BOX: f32 = 88.0;
/// Tallest message box of the pairing page (the longest takes five lines).
const PAIR_NOTICE: f32 = 190.0;

pub(crate) fn forget_label(pairing: &PairingModel) -> TextId {
    if pairing.confirm_forget {
        TextId::ForgetConfirm
    } else {
        TextId::ForgetPc
    }
}

/// «Forget this PC» takes two presses.
pub(crate) fn press_forget(pairing: &mut PairingModel, actions: &mut ScreenActions) {
    if pairing.confirm_forget {
        actions.pairing = Some(PairingCommand::Forget);
    }
    pairing.confirm_forget = !pairing.confirm_forget;
}

/// What the pairing page says in `phase`: the explanation and, apart, what
/// went wrong.
pub(crate) fn pairing_texts(phase: PairingPhase) -> (Option<TextId>, Option<(ToastKind, TextId)>) {
    let error = |error| {
        let text = match error {
            PairingError::Rejected => TextId::PairRejected,
            PairingError::Expired => TextId::PairExpired,
            PairingError::WrongCode => TextId::PairWrong,
            PairingError::Unreachable => TextId::PairUnreachable,
        };
        (ToastKind::Warning, text)
    };
    match phase {
        PairingPhase::NotApplicable | PairingPhase::Paired => (None, None),
        PairingPhase::Required(problem) => (Some(TextId::PairExplain), problem.map(error)),
        PairingPhase::Requesting => (Some(TextId::PairRequesting), None),
        PairingPhase::EnterCode(problem) => (Some(TextId::PairingHint), problem.map(error)),
        PairingPhase::Submitting => (Some(TextId::PairChecking), None),
        PairingPhase::Locked { .. } => (None, Some((ToastKind::Warning, TextId::PairLocked))),
        PairingPhase::Disabled => (None, Some((ToastKind::Error, TextId::PairDisabled))),
        PairingPhase::Downgrade => (None, Some((ToastKind::Error, TextId::PairDowngrade))),
        PairingPhase::Untrusted => (None, Some((ToastKind::Error, TextId::PairUntrusted))),
        PairingPhase::Storage => (None, Some((ToastKind::Error, TextId::PairStorage))),
        PairingPhase::HostError => (None, Some((ToastKind::Error, TextId::PairHostError))),
    }
}

/// The main button of the pairing page outside code entry.
pub(crate) fn pairing_action(phase: PairingPhase) -> Option<(TextId, PairingCommand)> {
    Some(match phase {
        PairingPhase::Required(_) => (TextId::Pair, PairingCommand::RequestCode),
        PairingPhase::Disabled => (TextId::TryAgain, PairingCommand::RequestCode),
        PairingPhase::Downgrade | PairingPhase::HostError => {
            (TextId::TryAgain, PairingCommand::Retry)
        }
        PairingPhase::Untrusted => (TextId::PairAgain, PairingCommand::RequestCode),
        PairingPhase::Storage => (TextId::ResetPairing, PairingCommand::Reset),
        PairingPhase::NotApplicable
        | PairingPhase::Paired
        | PairingPhase::Requesting
        | PairingPhase::EnterCode(_)
        | PairingPhase::Submitting
        | PairingPhase::Locked { .. } => return None,
    })
}

fn pairing_button(
    ui: &mut Ui<'_>,
    rocio: bool,
    key: &str,
    rect: Rect,
    label: TextId,
    primary: bool,
) -> bool {
    let label = ui.tr(label);
    if rocio {
        ui.liquid_button(key, rect, label, primary).clicked
    } else if primary {
        ui.primary_button(key, rect, label).clicked
    } else {
        ui.button(key, rect, label).clicked
    }
}

/// Pairing with the current PC: what is going on and the buttons on the
/// left; the code and its pad, or the PC, on the right.
fn pairing_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let rocio = model.rocio;
    let phase = model.pairing.view.phase;
    let typing = matches!(phase, PairingPhase::EnterCode(_) | PairingPhase::Submitting);
    let mut area = rect;
    let mut left = area.take_left(((area.w - theme.padding) * 0.52).round());
    area.take_left(theme.padding);

    let pc = model.connect.target.map(|endpoints| {
        let address = endpoints.control.ip().to_string();
        let name = model.connect.name_of(endpoints).map(str::to_owned);
        (name, address)
    });
    let title = left.take_top(LABEL + 4.0);
    ui.label(
        title,
        TextRole::BodyStrong,
        Align::Start,
        ui.tr(TextId::PairingTitle),
    );
    if let Some((name, address)) = &pc {
        let line = left.take_top(LABEL);
        let text = match name {
            Some(name) => format!("{name} · {address}"),
            None => address.clone(),
        };
        ui.label(line, TextRole::Dim, Align::Start, &text);
    }
    left.take_top(theme.gap * 2.0);

    // The buttons, from the bottom up.
    let row = left.take_bottom(CONTROL);
    let mut command = None;
    let [secondary, primary] = row.columns::<2>(theme.gap);
    match phase {
        PairingPhase::Requesting | PairingPhase::EnterCode(_) | PairingPhase::Submitting => {}
        _ => {
            if pairing_button(ui, rocio, "others", secondary, TextId::OtherPcs, false) {
                model.pairing.dismissed = true;
            }
        }
    }
    if let Some((label, action)) = pairing_action(phase) {
        // The long «Reset pairing data» takes the room of the row.
        let slot = if phase == PairingPhase::Storage {
            left.take_bottom(theme.gap);
            left.take_bottom(CONTROL)
        } else {
            primary
        };
        if pairing_button(ui, rocio, "action", slot, label, true) {
            command = Some(action);
        }
    }
    if matches!(phase, PairingPhase::Downgrade | PairingPhase::Untrusted)
        && model.pairing.view.stored
    {
        left.take_bottom(theme.gap);
        let forget = left.take_bottom(CONTROL);
        let label = forget_label(&model.pairing);
        if pairing_button(ui, rocio, "forget", forget, label, false) {
            press_forget(&mut model.pairing, actions);
        }
    }
    // The menu opened by itself: say how it closes and comes back. The
    // panel layout already says so in its footer.
    if rocio {
        left.take_bottom(theme.gap);
        let hint = left.take_bottom(LABEL);
        ui.label(
            hint,
            TextRole::Dim,
            Align::Start,
            ui.tr(TextId::HoldStickToToggle),
        );
    }
    left.take_bottom(theme.gap);

    // What is going on.
    let (explanation, problem) = pairing_texts(phase);
    if let Some((kind, text)) = problem {
        let notice = left.take_top(left.h.min(PAIR_NOTICE));
        // A one-line problem does not need the whole box.
        let short = matches!(
            phase,
            PairingPhase::Required(_) | PairingPhase::EnterCode(_)
        );
        let notice = Rect::new(
            notice.x,
            notice.y,
            notice.w,
            if short { notice.h.min(110.0) } else { notice.h },
        );
        ui.notice(notice, kind, ui.tr(text));
        if short {
            left = Rect::new(
                left.x,
                notice.bottom(),
                left.w,
                left.bottom() - notice.bottom(),
            );
        }
        left.take_top(theme.gap);
    }
    if let PairingPhase::Locked { remaining_secs } = phase {
        let line = left.take_top(LABEL + 12.0);
        let text = TextId::TryAgainIn.with(ui.language(), format!("{remaining_secs} s"));
        ui.label(line, TextRole::BodyStrong, Align::Start, &text);
    }
    if let Some(text) = explanation {
        ui.paragraph(left, TextRole::Body, ui.tr(text));
    }

    if typing {
        let mut pad = area;
        let [cancel, confirm] = pad.take_bottom(CONTROL).columns::<2>(theme.gap);
        pad.take_bottom(theme.gap);
        let boxes = pad.take_top(CODE_BOX);
        pad.take_top(theme.gap);
        let submitting = phase == PairingPhase::Submitting;
        // While the PC checks the code the digits do not change.
        let mut ignored = model.pairing.code.clone();
        let code = if submitting {
            &mut ignored
        } else {
            &mut model.pairing.code
        };
        let height = pad.h.min(KEYPAD);
        ui.digit_pad(
            "code",
            Rect::new(pad.x, pad.y, pad.w, height),
            code,
            CODE_DIGITS,
        );
        // Drawn after the pad, so a press shows its digit at once.
        for (index, cell) in boxes.columns::<CODE_DIGITS>(theme.gap).iter().enumerate() {
            ui.card(*cell);
            let digit = model.pairing.code.get(index..=index).unwrap_or("");
            ui.label(*cell, TextRole::Title, Align::Center, digit);
        }
        let cancel_clicked = pairing_button(ui, rocio, "cancel", cancel, TextId::Cancel, false);
        if !submitting && cancel_clicked {
            command = Some(PairingCommand::Cancel);
        }
        let complete = PairingCode::parse(&model.pairing.code);
        let ready = complete.is_some() && !submitting;
        if pairing_button(ui, rocio, "confirm", confirm, TextId::Confirm, ready) {
            if let Some(code) = complete.filter(|_| ready) {
                command = Some(PairingCommand::SubmitCode(code));
            }
        }
    } else {
        if phase == PairingPhase::Requesting
            && pairing_button(ui, rocio, "cancel", row, TextId::Cancel, false)
        {
            command = Some(PairingCommand::Cancel);
        }
        let name = pc.map_or_else(String::new, |(name, address)| name.unwrap_or(address));
        if rocio {
            let side = area.w.min(PC_CORE);
            let core = Rect::new(
                area.x + (area.w - side) * 0.5,
                area.y + (area.h - side) * 0.5,
                side,
                side,
            );
            ui.liquid_core(core, ui.tr(TextId::StateNotPaired), &name, "");
        } else {
            let card = Rect::new(area.x, area.y, area.w, area.h.min(160.0));
            ui.card(card);
            let mut inner = card.inset(theme.padding);
            let state = inner.take_top(48.0);
            ui.label_colored(
                state,
                TextRole::BodyStrong,
                theme.warning,
                ui.tr(TextId::StateNotPaired),
            );
            ui.label(inner.take_top(LABEL), TextRole::Body, Align::Start, &name);
        }
    }
    actions.pairing = actions.pairing.or(command);
}

// ----------------------------------------------------------------- Stream

fn unavailable_card(ui: &mut Ui<'_>, rect: Rect, text: TextId) {
    let theme = *ui.theme();
    let card = Rect::new(rect.x, rect.y, rect.w, rect.h.min(160.0));
    ui.card(card);
    ui.paragraph(card.inset(theme.padding), TextRole::Body, ui.tr(text));
}

fn stream_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    let unavailable = match model.remote.availability(&model.status) {
        RemoteAvailability::Ready => None,
        RemoteAvailability::NotConnected => Some(TextId::ConnectToChangeSettings),
        RemoteAvailability::PcTooOld => Some(TextId::PcTooOldForSettings),
        RemoteAvailability::Loading => Some(TextId::LoadingSettings),
    };
    if let Some(text) = unavailable {
        unavailable_card(ui, rect, text);
        return;
    }
    let remote = &mut model.remote;
    let mut area = rect;
    let auto_drs = remote.bool(SettingId::AUTO_DRS).unwrap_or(false);
    let drs_bounds = remote
        .u32(SettingId::DRS_MIN_PERCENT)
        .zip(remote.u32(SettingId::DRS_MAX_PERCENT));

    // Preset: resolution, bitrate and resampling together.
    let restart = apply_hint(remote.descriptor(SettingId::EYE_WIDTH).map(|d| d.apply));
    let quality_hint = if auto_drs {
        Some(TextId::AutoDrsMayLowerQuality)
    } else {
        restart
    };
    heading(
        ui,
        area.take_top(LABEL),
        TextId::QualityPreset,
        quality_hint,
    );
    let names: Vec<&str> = PRESETS
        .iter()
        .map(|preset| ui.tr(preset.name))
        .chain([ui.tr(TextId::PresetCustom)])
        .collect();
    let mut preset = remote.preset().unwrap_or(PRESETS.len());
    if ui
        .segmented("preset", area.take_top(CONTROL), &names, &mut preset)
        .changed
    {
        remote.apply_preset(preset);
    }
    area.take_top(theme.gap);

    // Bitrate and render scale.
    let [bitrate_rect, scale_rect] = area.take_top(SLIDER).columns::<2>(theme.padding);
    if let (Some(kbps), Some((min, max, _))) = (
        remote.u32(SettingId::BITRATE_KBPS),
        remote.u32_range(SettingId::BITRATE_KBPS),
    ) {
        let mut mbps = kbps as f32 / 1_000.0;
        let text = format!("{mbps:.0} Mbps");
        let (min, max) = (min as f32 / 1_000.0, max as f32 / 1_000.0);
        if ui
            .slider(
                "bitrate",
                bitrate_rect,
                ui.tr(TextId::Bitrate),
                &text,
                &mut mbps,
                min,
                max,
                1.0,
            )
            .changed
        {
            remote.edit(
                SettingId::BITRATE_KBPS,
                SettingValue::U32((mbps * 1_000.0).round() as u32),
            );
        }
    }
    if let (Some(percent), Some((min, max, step))) = (
        remote.u32(SettingId::RENDER_SCALE_PERCENT),
        remote.u32_range(SettingId::RENDER_SCALE_PERCENT),
    ) {
        let mut value = percent as f32;
        let text = if auto_drs {
            let (lo, hi) = drs_bounds.unwrap_or((min, max));
            format!("{} ({lo}-{hi} %)", ui.tr(TextId::Auto))
        } else {
            format!("{percent} %")
        };
        if ui
            .slider(
                "scale",
                scale_rect,
                ui.tr(TextId::RenderScale),
                &text,
                &mut value,
                min as f32,
                max as f32,
                step as f32,
            )
            .changed
        {
            remote.edit(
                SettingId::RENDER_SCALE_PERCENT,
                SettingValue::U32(value.round() as u32),
            );
        }
    }
    area.take_top(theme.gap);

    // Switches.
    let [abr_rect, drs_rect] = area.take_top(theme.row_height).columns::<2>(theme.padding);
    for (key, id, label, rect) in [
        ("abr", SettingId::ABR, TextId::AdaptiveBitrate, abr_rect),
        ("drs", SettingId::AUTO_DRS, TextId::AutoDrs, drs_rect),
    ] {
        if let Some(mut value) = remote.bool(id) {
            if ui.toggle(key, rect, ui.tr(label), &mut value).changed {
                remote.edit(id, SettingValue::Bool(value));
            }
        }
    }
    area.take_top(theme.gap);

    // Choices.
    let codec_names = ["Auto", "H.264", "HEVC", "AV1"];
    for (key, id, label, names) in [
        ("codec", SettingId::CODEC, TextId::Codec, &codec_names[..]),
        (
            "resample",
            SettingId::RESAMPLE,
            TextId::Resampling,
            &RESAMPLE_NAMES[..],
        ),
    ] {
        let (Some(choice), Some(descriptor)) = (remote.choice(id), remote.descriptor(id)) else {
            continue;
        };
        let SettingRange::Enum { options } = descriptor.range else {
            continue;
        };
        let announced = options;
        let mut options = usize::from(options).min(names.len());
        if id == SettingId::CODEC && !model.av1_decode_supported {
            options = options.min(3);
        }
        if id == SettingId::RESAMPLE {
            options = 1 + usize::from(announced > RESAMPLE_VALUES[1]);
        }
        let hint = apply_hint(Some(descriptor.apply));
        heading(ui, area.take_top(LABEL), label, hint);
        let resample = id == SettingId::RESAMPLE;
        let mut selected = if resample {
            resample_choice(choice)
        } else {
            usize::from(choice)
        };
        if ui
            .segmented(
                key,
                area.take_top(CONTROL),
                &names[..options],
                &mut selected,
            )
            .changed
        {
            let value = if resample {
                RESAMPLE_VALUES.get(selected).copied()
            } else {
                u8::try_from(selected).ok()
            };
            if let Some(value) = value {
                remote.edit(id, SettingValue::Enum(value));
            }
        }
        area.take_top(theme.gap);
    }

    if let (Some(sharpness), Some((min, max, step))) = (
        remote.u32(SettingId::SHARPNESS_PERCENT),
        remote.u32_range(SettingId::SHARPNESS_PERCENT),
    ) {
        let mut value = sharpness as f32;
        let text = format!("{sharpness} %");
        if ui
            .slider(
                "sharpness",
                area.take_top(CONTROL),
                ui.tr(TextId::Sharpness),
                &text,
                &mut value,
                min as f32,
                max as f32,
                step as f32,
            )
            .changed
        {
            remote.edit(
                SettingId::SHARPNESS_PERCENT,
                SettingValue::U32(value.round() as u32),
            );
        }
        area.take_top(theme.gap);
    }

    // Resolution in use, then the outcome of the last change.
    if let (Some(width), Some(height)) = (
        remote.u32(SettingId::EYE_WIDTH),
        remote.u32(SettingId::EYE_HEIGHT),
    ) {
        let hz = remote
            .u32(SettingId::REFRESH_HZ)
            .map(|hz| format!(" · {hz} Hz"))
            .unwrap_or_default();
        let drs_suffix = if auto_drs {
            let bounds = drs_bounds
                .or_else(|| {
                    remote
                        .u32_range(SettingId::RENDER_SCALE_PERCENT)
                        .map(|(min, max, _)| (min, max))
                })
                .map(|(lo, hi)| format!(" {lo}-{hi} %"))
                .unwrap_or_default();
            format!(" · {}{bounds}", ui.tr(TextId::AutoDrs))
        } else {
            remote
                .u32(SettingId::RENDER_SCALE_PERCENT)
                .filter(|&pct| pct != 100)
                .map(|pct| format!(" · {pct} %"))
                .unwrap_or_default()
        };
        let text = format!(
            "{} {width} × {height}{hz}{drs_suffix}",
            ui.tr(TextId::ResolutionPerEye)
        );
        let line = area.take_top(LABEL);
        if auto_drs {
            ui.label_colored(line, TextRole::Dim, theme.warning, &text);
        } else {
            ui.label(line, TextRole::Dim, Align::Start, &text);
        }
    }
    if let Some((kind, text)) = remote.notice() {
        let notice = area.take_bottom(area.h.min(56.0));
        ui.toast(notice, kind, ui.tr(text));
    }
}

// ------------------------------------------------------------------ Audio

fn audio_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    let unavailable = match model.remote.availability(&model.status) {
        RemoteAvailability::Ready => None,
        RemoteAvailability::NotConnected => Some(TextId::ConnectToChangeSettings),
        RemoteAvailability::PcTooOld => Some(TextId::PcTooOldForSettings),
        RemoteAvailability::Loading => Some(TextId::LoadingSettings),
    };
    if let Some(text) = unavailable {
        unavailable_card(ui, rect, text);
        return;
    }
    let remote = &mut model.remote;
    let has_audio = remote.bool(SettingId::AUDIO_ENABLED).is_some()
        || remote.bool(SettingId::MIC_ENABLED).is_some()
        || remote.u32(SettingId::AUDIO_VOLUME_PERCENT).is_some()
        || remote.u32(SettingId::MIC_GAIN_PERCENT).is_some();
    if !has_audio {
        unavailable_card(ui, rect, TextId::AudioUnavailable);
        return;
    }
    let mut area = rect;

    // Audio & microphone enable switches (v0.9).
    if remote.bool(SettingId::AUDIO_ENABLED).is_some()
        || remote.bool(SettingId::MIC_ENABLED).is_some()
    {
        let [audio_rect, mic_rect] = area.take_top(theme.row_height).columns::<2>(theme.padding);
        for (key, id, label, rect) in [
            ("audio", SettingId::AUDIO_ENABLED, TextId::Audio, audio_rect),
            ("mic", SettingId::MIC_ENABLED, TextId::Microphone, mic_rect),
        ] {
            if let Some(mut value) = remote.bool(id) {
                if ui.toggle(key, rect, ui.tr(label), &mut value).changed {
                    remote.edit(id, SettingValue::Bool(value));
                }
            }
        }
        area.take_top(theme.gap * 2.0);
    }

    // Audio playback volume (0..=150%) and microphone gain (0..=200%).
    if remote.u32(SettingId::AUDIO_VOLUME_PERCENT).is_some()
        || remote.u32(SettingId::MIC_GAIN_PERCENT).is_some()
    {
        let [vol_rect, gain_rect] = area.take_top(SLIDER).columns::<2>(theme.padding);
        for (key, id, label, rect) in [
            (
                "audio-volume",
                SettingId::AUDIO_VOLUME_PERCENT,
                TextId::AudioVolume,
                vol_rect,
            ),
            (
                "mic-gain",
                SettingId::MIC_GAIN_PERCENT,
                TextId::MicGain,
                gain_rect,
            ),
        ] {
            if let (Some(percent), Some((min, max, step))) = (remote.u32(id), remote.u32_range(id))
            {
                let mut value = percent as f32;
                let text = format!("{percent} %");
                if ui
                    .slider(
                        key,
                        rect,
                        ui.tr(label),
                        &text,
                        &mut value,
                        min as f32,
                        max as f32,
                        step as f32,
                    )
                    .changed
                {
                    remote.edit(id, SettingValue::U32(value.round() as u32));
                }
            }
        }
        area.take_top(theme.gap);
    }

    if let Some((kind, text)) = remote.notice() {
        let notice = area.take_bottom(area.h.min(56.0));
        ui.toast(notice, kind, ui.tr(text));
    }
}

// ---------------------------------------------------------------- Display

fn display_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut area = rect;

    heading(ui, area.take_top(LABEL), TextId::RefreshRate, None);
    let supported = model.display_refresh.supported().to_vec();
    if supported.is_empty() {
        let notice = area.take_top(64.0);
        ui.notice(notice, ToastKind::Info, ui.tr(TextId::RefreshUnavailable));
    } else {
        let names: Vec<String> = supported
            .iter()
            .map(|hz| format!("{} Hz", hz.round()))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let current = model.display_refresh.current_hz;
        let mut selected = supported
            .iter()
            .position(|hz| (hz - current).abs() < 0.5)
            .unwrap_or(usize::MAX);
        if ui
            .segmented("refresh", area.take_top(CONTROL), &names, &mut selected)
            .changed
        {
            if let Some(&hz) = supported.get(selected) {
                actions.refresh_hz = Some(hz);
                model.display_refresh.current_hz = hz;
            }
        }
    }
    area.take_top(theme.gap * 2.0);

    let restart = (model.optics != model.startup_optics).then_some(TextId::AppliesNextAppStart);
    heading(ui, area.take_top(LABEL), TextId::Optics, restart);
    let names = [ui.tr(TextId::OpticsNominal), ui.tr(TextId::OpticsHeadset)];
    actions.optics_changed |= ui
        .segmented("optics", area.take_top(CONTROL), &names, &mut model.optics)
        .changed;
    area.take_top(theme.gap * 2.0);
    desktop_video_section(ui, &mut area, model);
}

/// Settings 22–23: size and bitrate of the desktop video (the in-VR
/// desktop layer and desktop mode). Shown when the PC lists them.
fn desktop_video_section(ui: &mut Ui<'_>, area: &mut Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    if model.remote.availability(&model.status) != RemoteAvailability::Ready {
        return;
    }
    let remote = &mut model.remote;
    let resolution = remote
        .choice(SettingId::DESKTOP_RESOLUTION)
        .zip(remote.descriptor(SettingId::DESKTOP_RESOLUTION));
    let bitrate = remote
        .u32(SettingId::DESKTOP_BITRATE_KBPS)
        .zip(remote.u32_range(SettingId::DESKTOP_BITRATE_KBPS));
    if resolution.is_none() && bitrate.is_none() {
        return;
    }
    heading(ui, area.take_top(LABEL), TextId::DesktopVideo, None);
    if let Some((choice, descriptor)) = resolution {
        let names = [
            ui.tr(TextId::DesktopResolutionNative),
            "900p",
            "720p",
            "540p",
        ];
        let options = match descriptor.range {
            SettingRange::Enum { options } => usize::from(options).min(names.len()),
            _ => 0,
        };
        if options > 0 {
            let line = area.take_top(LABEL);
            ui.label(
                line,
                TextRole::Dim,
                Align::Start,
                ui.tr(TextId::DesktopResolution),
            );
            let mut selected = usize::from(choice);
            if ui
                .segmented(
                    "desktop_resolution",
                    area.take_top(CONTROL),
                    &names[..options],
                    &mut selected,
                )
                .changed
            {
                if let Ok(selected) = u8::try_from(selected) {
                    remote.edit(SettingId::DESKTOP_RESOLUTION, SettingValue::Enum(selected));
                }
            }
            area.take_top(theme.gap);
        }
    }
    if let Some((kbps, (min, max, _))) = bitrate {
        let mut mbps = kbps as f32 / 1_000.0;
        let text = format!("{mbps:.0} Mbps");
        if ui
            .slider(
                "desktop_bitrate",
                area.take_top(SLIDER),
                ui.tr(TextId::DesktopBitrate),
                &text,
                &mut mbps,
                min as f32 / 1_000.0,
                max as f32 / 1_000.0,
                1.0,
            )
            .changed
        {
            remote.edit(
                SettingId::DESKTOP_BITRATE_KBPS,
                SettingValue::U32((mbps * 1_000.0).round() as u32),
            );
        }
    }
    let hint = area.take_top(LABEL);
    ui.label(
        hint,
        TextRole::Dim,
        Align::Start,
        ui.tr(TextId::DesktopVideoHint),
    );
}

// ---------------------------------------------------------------- Desktop

fn desktop_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut area = rect;
    let desktop = &mut model.desktop;

    heading(ui, area.take_top(LABEL), TextId::Monitor, None);
    if !desktop.view.available {
        let notice = area.take_top(64.0);
        ui.notice(notice, ToastKind::Info, ui.tr(TextId::DesktopUnavailable));
        let hint = area.take_top(LABEL);
        ui.label(
            hint,
            TextRole::Dim,
            Align::Start,
            ui.tr(TextId::DesktopUnavailableHint),
        );
    } else if desktop.view.monitors.is_empty() {
        let notice = area.take_top(64.0);
        ui.notice(notice, ToastKind::Info, ui.tr(TextId::DesktopNoMonitors));
    } else {
        let names: Vec<String> = desktop
            .view
            .monitors
            .iter()
            .map(|monitor| format!("{} · {}×{}", monitor.name, monitor.width, monitor.height))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut selected = desktop
            .view
            .showing
            .and_then(|id| desktop.view.monitors.iter().position(|m| m.id == id))
            .unwrap_or(usize::MAX);
        if ui
            .segmented("monitor", area.take_top(CONTROL), &names, &mut selected)
            .changed
        {
            actions.desktop_source = desktop.view.monitors.get(selected).map(|m| m.id);
        }
        if desktop.view.showing.is_none() {
            let line = area.take_top(LABEL);
            ui.label(
                line,
                TextRole::Dim,
                Align::Start,
                ui.tr(TextId::DesktopVrRunning),
            );
        }
    }
    area.take_top(theme.gap * 2.0);

    let layout = &mut desktop.layout;
    let distance_text = format!("{:.1} m", layout.distance_m);
    let (low, high) = snail_openxr_client::DESKTOP_DISTANCE_RANGE;
    actions.desktop_layout_changed |= ui
        .slider(
            "distance",
            area.take_top(theme.row_height * 1.3),
            ui.tr(TextId::Distance),
            &distance_text,
            &mut layout.distance_m,
            low,
            high,
            0.1,
        )
        .changed;
    let width_text = format!("{:.1} m", layout.width_m);
    let (low, high) = snail_openxr_client::DESKTOP_WIDTH_RANGE;
    actions.desktop_layout_changed |= ui
        .slider(
            "width",
            area.take_top(theme.row_height * 1.3),
            ui.tr(TextId::ScreenSize),
            &width_text,
            &mut layout.width_m,
            low,
            high,
            0.1,
        )
        .changed;
    actions.desktop_layout_changed |= ui
        .toggle(
            "curved",
            area.take_top(theme.row_height),
            ui.tr(TextId::CurvedScreen),
            &mut layout.curved,
        )
        .changed;
    area.take_top(theme.gap);
    let row = area.take_top(CONTROL);
    if desktop.view.overlay_available && desktop.view.showing.is_none() {
        let recenter_w = 240.0_f32.min(row.w * 0.32);
        let recenter_rect = Rect::new(row.x, row.y, recenter_w, row.h);
        let overlay_x = recenter_rect.right() + theme.gap;
        let overlay_rect = Rect::new(overlay_x, row.y, (row.right() - overlay_x).max(0.0), row.h);
        actions.desktop_recenter |= ui
            .button("recenter", recenter_rect, ui.tr(TextId::Recenter))
            .clicked;
        if ui
            .button(
                "toggle_vr_desktop",
                overlay_rect,
                ui.tr(TextId::ToggleVrDesktop),
            )
            .clicked
        {
            actions.toggle_vr_desktop = true;
            actions.close = true;
        }
    } else {
        let button = Rect::new(row.x, row.y, row.w.min(360.0), row.h);
        actions.desktop_recenter |= ui
            .button("recenter", button, ui.tr(TextId::Recenter))
            .clicked;
    }
    if desktop.view.keyboard_available {
        area.take_top(theme.gap);
        let kbd_row = area.take_top(CONTROL);
        let kbd_button = Rect::new(kbd_row.x, kbd_row.y, kbd_row.w.min(420.0), kbd_row.h);
        if ui
            .button(
                "toggle_virtual_keyboard",
                kbd_button,
                ui.tr(TextId::ToggleVirtualKeyboard),
            )
            .clicked
        {
            actions.toggle_keyboard = true;
            actions.close = true;
        }
    }
}

// ----------------------------------------------- Imagen and Audio (lens)

/// Band of the big readout above a stop scale.
const READOUT: f32 = 72.0;
/// Space between the rows of modules, and between their columns.
const MODULE_GAP: f32 = 18.0;
const GUTTER: f32 = 36.0;
/// Room under a ruler for the switch that automates it.
const RULER_SWITCH: f32 = 8.0 + CONTROL;
/// Width of the codec module; resampling gets the rest of the row.
const CODEC_W: f32 = 380.0;
/// Height of the desktop resolution bars' module body.
const DESKTOP_BARS: f32 = 150.0;
/// Line at the bottom of a settings screen with the last change's outcome.
const NOTICE_LINE: f32 = 36.0;
/// Caption over a level drop, the drop's largest diameter and the width of
/// its switch.
const LEVEL_CAPTION: f32 = 44.0;
const LEVEL_DROP: f32 = 380.0;
const LEVEL_SWITCH: f32 = 260.0;

/// Why the PC's settings cannot be shown, if they cannot.
fn remote_unavailable(model: &MenuModel) -> Option<TextId> {
    match model.remote.availability(&model.status) {
        RemoteAvailability::Ready => None,
        RemoteAvailability::NotConnected => Some(TextId::ConnectToChangeSettings),
        RemoteAvailability::PcTooOld => Some(TextId::PcTooOldForSettings),
        RemoteAvailability::Loading => Some(TextId::LoadingSettings),
    }
}

/// A screen that has nothing to set yet says why, in a paragraph (the lens
/// has no cards).
fn lens_unavailable(ui: &mut Ui<'_>, rect: Rect, text: TextId) {
    let theme = *ui.theme();
    let area = rect.inset_xy(0.0, theme.gap * 2.0);
    let width = area.w.min(620.0);
    ui.paragraph(
        Rect::new(area.x, area.y, width, area.h),
        TextRole::Body,
        ui.tr(text),
    );
}

/// The outcome of the last change as a status line: a dim dot while it
/// applies or once applied, the warning dot when the PC refused it.
fn notice_line(ui: &mut Ui<'_>, rect: Rect, notice: Option<(ToastKind, TextId)>) {
    let Some((kind, text)) = notice else {
        return;
    };
    let theme = *ui.theme();
    let tone = match kind {
        ToastKind::Warning | ToastKind::Error => theme.warning,
        _ => theme.text_dim,
    };
    ui.status_line(rect, tone, ui.tr(text));
}

/// When a setting takes effect, short enough for a module's title line.
fn apply_note(apply: Option<SettingApply>) -> Option<TextId> {
    match apply? {
        SettingApply::RestartsStream => Some(TextId::RestartsStream),
        SettingApply::NextLaunch => Some(TextId::OnServerRestart),
        SettingApply::Live | SettingApply::ClientOnly => None,
    }
}

/// Ticks of a ruler over `min..max`: figures on 3 to 5 round values, short
/// ticks between them.
fn ruler_marks(min: f32, max: f32) -> (f32, f32) {
    let span = (max - min).max(1.0);
    let major = [1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0, 200.0, 500.0]
        .into_iter()
        .find(|major| span / major <= 5.0)
        .unwrap_or(1_000.0);
    (major / 5.0, major)
}

/// A u32 setting on a ruler, in `unit`s of `divisor` (Mbps from kbps).
/// Returns the new value when dragged.
fn setting_ruler(
    ui: &mut Ui<'_>,
    key: &str,
    rect: Rect,
    value: u32,
    (min, max, step): (u32, u32, u32),
    divisor: f32,
    reference: Option<f32>,
) -> Option<u32> {
    let (min, max) = (min as f32 / divisor, max as f32 / divisor);
    let (minor, major) = ruler_marks(min, max);
    let scale = RulerScale {
        min,
        max,
        step: (step as f32 / divisor).max(1.0),
        minor,
        major,
        reference,
    };
    let mut shown = value as f32 / divisor;
    ui.ruler(key, rect, &mut shown, &scale)
        .changed
        .then(|| (shown * divisor).round() as u32)
}

/// Imagen · Stream (HUD-7): the resolution per eye, big, over the preset's
/// stop scale; bitrate and render scale on rulers, each with the switch
/// that automates it; codec and resampling as liquid selections.
fn stream_screen(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    if let Some(text) = remote_unavailable(model) {
        return lens_unavailable(ui, rect, text);
    }
    let remote = &mut model.remote;
    let mut area = rect;
    let notice = area.take_bottom(NOTICE_LINE);
    let auto_drs = remote.bool(SettingId::AUTO_DRS).unwrap_or(false);
    let size = remote
        .u32(SettingId::EYE_WIDTH)
        .zip(remote.u32(SettingId::EYE_HEIGHT));

    let module = area.take_top(RULE + MODULE_HEAD + READOUT + STOP_SCALE);
    let mut body = ui.module(module, ui.tr(TextId::QualityPreset), None);
    if auto_drs {
        let text = ui.tr(TextId::AutoDrsMayLowerQuality);
        ui.module_note(module, text, theme.text_dim, Some(theme.warning));
    } else if let Some(note) = apply_note(remote.descriptor(SettingId::EYE_WIDTH).map(|d| d.apply))
    {
        ui.module_note(module, ui.tr(note), theme.text_dim, None);
    }
    let figure = size.map_or_else(|| "-".to_owned(), |(w, h)| format!("{w} × {h}"));
    let readout = body.take_top(READOUT);
    ui.big_readout(readout, &figure, Some(ui.tr(TextId::PerEye)), Align::Start);
    let names: Vec<&str> = PRESETS
        .iter()
        .map(|preset| ui.tr(preset.name))
        .chain([ui.tr(TextId::PresetCustom)])
        .collect();
    let mut preset = remote.preset().unwrap_or(PRESETS.len());
    if ui.stop_scale("preset", body, &names, &mut preset).changed {
        remote.apply_preset(preset);
    }
    area.take_top(MODULE_GAP);

    let row = area.take_top(RULE + MODULE_HEAD + RULER + RULER_SWITCH);
    // Sharpness is the third amount of the row, when the PC lists it.
    let sharpness = remote
        .u32(SettingId::SHARPNESS_PERCENT)
        .zip(remote.u32_range(SettingId::SHARPNESS_PERCENT));
    let (bitrate_rect, scale_rect, sharpness_rect) = if sharpness.is_some() {
        let [bitrate, scale, sharpness] = row.columns::<3>(GUTTER);
        (bitrate, scale, Some(sharpness))
    } else {
        let [bitrate, scale] = row.columns::<2>(GUTTER);
        (bitrate, scale, None)
    };
    // Bitrate: the diamond is what the preset of this resolution sends.
    let bitrate = remote.u32(SettingId::BITRATE_KBPS);
    let readout = bitrate.map(|kbps| format!("{:.0} Mbps", kbps as f32 / 1_000.0));
    let mut body = ui.module(bitrate_rect, ui.tr(TextId::Bitrate), readout.as_deref());
    let ruler = body.take_top(RULER);
    if let (Some(kbps), Some(range)) = (bitrate, remote.u32_range(SettingId::BITRATE_KBPS)) {
        let reference = size
            .and_then(|(w, h)| {
                PRESETS
                    .iter()
                    .find(|preset| preset.eye_width == w && preset.eye_height == h)
            })
            .map(|preset| preset.bitrate_kbps as f32 / 1_000.0);
        if let Some(kbps) = setting_ruler(ui, "bitrate", ruler, kbps, range, 1_000.0, reference) {
            remote.edit(SettingId::BITRATE_KBPS, SettingValue::U32(kbps));
        }
    }
    body.take_top(RULER_SWITCH - CONTROL);
    let abr_rect = body.take_top(CONTROL);
    // Render scale: the diamond marks 100 %.
    let scale = remote.u32(SettingId::RENDER_SCALE_PERCENT);
    // With Auto-DRS the PC picks the scale (its bounds are in the flat
    // panel): «Auto» is all that fits the title line of a column of three.
    let readout = scale.map(|percent| {
        if auto_drs {
            ui.tr(TextId::Auto).to_owned()
        } else {
            format!("{percent} %")
        }
    });
    let mut body = ui.module(scale_rect, ui.tr(TextId::RenderScale), readout.as_deref());
    let ruler = body.take_top(RULER);
    if let (Some(percent), Some(range)) = (scale, remote.u32_range(SettingId::RENDER_SCALE_PERCENT))
    {
        if let Some(percent) = setting_ruler(ui, "scale", ruler, percent, range, 1.0, Some(100.0)) {
            remote.edit(SettingId::RENDER_SCALE_PERCENT, SettingValue::U32(percent));
        }
    }
    body.take_top(RULER_SWITCH - CONTROL);
    let drs_rect = body.take_top(CONTROL);
    for (key, id, label, rect) in [
        ("abr", SettingId::ABR, TextId::AdaptiveBitrate, abr_rect),
        ("drs", SettingId::AUTO_DRS, TextId::AutoDrs, drs_rect),
    ] {
        if let Some(mut value) = remote.bool(id) {
            if ui
                .drop_toggle(key, rect, Some(ui.tr(label)), &mut value)
                .changed
            {
                remote.edit(id, SettingValue::Bool(value));
            }
        }
    }
    if let (Some((value, range)), Some(rect)) = (sharpness, sharpness_rect) {
        let readout = format!("{value} %");
        let mut body = ui.module(rect, ui.tr(TextId::Sharpness), Some(&readout));
        let ruler = body.take_top(RULER);
        if let Some(next) = setting_ruler(ui, "sharpness", ruler, value, range, 1.0, Some(0.0)) {
            remote.edit(SettingId::SHARPNESS_PERCENT, SettingValue::U32(next));
        }
    }
    area.take_top(MODULE_GAP);

    let mut row = area.take_top(RULE + MODULE_HEAD + CONTROL);
    let codec_rect = row.take_left(CODEC_W.min(row.w * 0.4));
    row.take_left(GUTTER);
    let codec_names = ["Auto", "H.264", "HEVC", "AV1"];
    for (key, id, label, names, rect) in [
        (
            "codec",
            SettingId::CODEC,
            TextId::Codec,
            &codec_names[..],
            codec_rect,
        ),
        (
            "resample",
            SettingId::RESAMPLE,
            TextId::Resampling,
            &RESAMPLE_NAMES[..],
            row,
        ),
    ] {
        let (Some(choice), Some(descriptor)) = (remote.choice(id), remote.descriptor(id)) else {
            continue;
        };
        let SettingRange::Enum { options } = descriptor.range else {
            continue;
        };
        let announced = options;
        let mut options = usize::from(options).min(names.len());
        if id == SettingId::CODEC && !model.av1_decode_supported {
            options = options.min(3);
        }
        if id == SettingId::RESAMPLE {
            options = 1 + usize::from(announced > RESAMPLE_VALUES[1]);
        }
        let body = ui.module(rect, ui.tr(label), None);
        if let Some(note) = apply_note(Some(descriptor.apply)) {
            ui.module_note(rect, ui.tr(note), theme.text_dim, None);
        }
        let resample = id == SettingId::RESAMPLE;
        let mut selected = if resample {
            resample_choice(choice)
        } else {
            usize::from(choice)
        };
        if ui
            .liquid_select(key, body, &names[..options], &mut selected)
            .changed
        {
            let value = if resample {
                RESAMPLE_VALUES.get(selected).copied()
            } else {
                u8::try_from(selected).ok()
            };
            if let Some(value) = value {
                remote.edit(id, SettingValue::Enum(value));
            }
        }
    }
    notice_line(ui, notice, remote.notice());
}

/// Imagen · Pantalla (HUD-7): the refresh rate, big, over its stop scale;
/// the optics as a liquid selection; with a PC, the desktop video as
/// proportional bars and a ruler.
fn display_screen(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut area = rect;
    let notice = area.take_bottom(NOTICE_LINE);
    let row = area.take_top(RULE + MODULE_HEAD + READOUT + STOP_SCALE);
    let [refresh_rect, optics_rect] = row.columns::<2>(GUTTER);

    let mut body = ui.module(refresh_rect, ui.tr(TextId::RefreshRate), None);
    let supported = model.display_refresh.supported().to_vec();
    if supported.is_empty() {
        let text = body.inset_xy(0.0, theme.gap);
        ui.paragraph(text, TextRole::Dim, ui.tr(TextId::RefreshUnavailable));
    } else {
        let current = model.display_refresh.current_hz;
        let figure = if current > 0.5 {
            format!("{:.0}", current.round())
        } else {
            "-".to_owned()
        };
        ui.big_readout(body.take_top(READOUT), &figure, Some("Hz"), Align::Start);
        let names: Vec<String> = supported
            .iter()
            .map(|hz| format!("{:.0}", hz.round()))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut selected = supported
            .iter()
            .position(|hz| (hz - current).abs() < 0.5)
            .unwrap_or(usize::MAX);
        if ui
            .stop_scale("refresh", body, &names, &mut selected)
            .changed
        {
            if let Some(&hz) = supported.get(selected) {
                actions.refresh_hz = Some(hz);
                model.display_refresh.current_hz = hz;
            }
        }
    }

    // The optics apply when SnailXR opens again: said in the accent once
    // changed, so it is not missed.
    let mut body = ui.module(optics_rect, ui.tr(TextId::Optics), None);
    if model.optics != model.startup_optics {
        ui.module_note(optics_rect, ui.tr(TextId::OnReopen), theme.accent_ink, None);
    }
    // Level with the big figure on the left.
    body.take_top((READOUT - CONTROL) * 0.5);
    let names = [ui.tr(TextId::OpticsNominal), ui.tr(TextId::OpticsHeadset)];
    actions.optics_changed |= ui
        .liquid_select("optics", body.take_top(CONTROL), &names, &mut model.optics)
        .changed;
    body.take_top(theme.gap * 2.0);
    ui.paragraph(body, TextRole::Dim, ui.tr(TextId::AppliesNextAppStart));
    area.take_top(MODULE_GAP);

    if remote_unavailable(model).is_none() {
        desktop_video_modules(ui, area, model);
        notice_line(ui, notice, model.remote.notice());
    }
}

/// Settings 22–23 in the lens: the desktop resolution as bars as tall as
/// the pixels they send, and its bitrate on a ruler. Shown when the PC
/// lists them.
fn desktop_video_modules(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    let remote = &mut model.remote;
    let resolution = remote
        .choice(SettingId::DESKTOP_RESOLUTION)
        .zip(remote.descriptor(SettingId::DESKTOP_RESOLUTION));
    let bitrate = remote
        .u32(SettingId::DESKTOP_BITRATE_KBPS)
        .zip(remote.u32_range(SettingId::DESKTOP_BITRATE_KBPS));
    if resolution.is_none() && bitrate.is_none() {
        return;
    }
    let mut area = rect;
    let row = area.take_top(RULE + MODULE_HEAD + DESKTOP_BARS);
    let [bars_rect, bitrate_rect] = row.columns::<2>(GUTTER);
    if let Some((choice, descriptor)) = resolution {
        let options = match descriptor.range {
            SettingRange::Enum { options } => usize::from(options).min(4),
            _ => 0,
        };
        // Pixels sent against the monitor on show (1080p when unknown).
        let view = &model.desktop.view;
        let native = view
            .showing
            .and_then(|id| view.monitors.iter().find(|monitor| monitor.id == id))
            .or(view.monitors.first())
            .map_or(1_080.0, |monitor| monitor.height.max(1) as f32);
        let share = |lines: f32| (lines.min(native) / native).powi(2);
        let items = [
            (ui.tr(TextId::DesktopResolutionNative), 1.0),
            ("900p", share(900.0)),
            ("720p", share(720.0)),
            ("540p", share(540.0)),
        ];
        let body = ui.module(bars_rect, ui.tr(TextId::DesktopResolution), None);
        let mut selected = usize::from(choice);
        if options > 0
            && ui
                .size_bars(
                    "desktop_resolution",
                    body.inset_xy(0.0, 8.0),
                    &items[..options],
                    &mut selected,
                )
                .changed
        {
            if let Ok(selected) = u8::try_from(selected) {
                remote.edit(SettingId::DESKTOP_RESOLUTION, SettingValue::Enum(selected));
            }
        }
    }
    if let Some((kbps, range)) = bitrate {
        let readout = format!("{:.0} Mbps", kbps as f32 / 1_000.0);
        let mut body = ui.module(bitrate_rect, ui.tr(TextId::DesktopBitrate), Some(&readout));
        let ruler = body.take_top(RULER);
        if let Some(kbps) = setting_ruler(ui, "desktop_bitrate", ruler, kbps, range, 1_000.0, None)
        {
            remote.edit(SettingId::DESKTOP_BITRATE_KBPS, SettingValue::U32(kbps));
        }
    }
    area.take_top(theme.gap);
    let hint = area.take_top(NOTICE_LINE);
    ui.label(
        hint,
        TextRole::Dim,
        Align::Start,
        ui.tr(TextId::DesktopVideoHint),
    );
}

/// Audio (HUD-7): «What you hear» and «What you say» as two level drops
/// with the 100 % line, each with its switch under it. The level is the
/// chosen value, not a live signal (plan, decision 4); a switched-off drop
/// drains and keeps its figure, dim, for when it comes back.
fn audio_screen(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel) {
    let theme = *ui.theme();
    if let Some(text) = remote_unavailable(model) {
        return lens_unavailable(ui, rect, text);
    }
    let remote = &mut model.remote;
    let levels = [
        (
            "volume",
            SettingId::AUDIO_VOLUME_PERCENT,
            SettingId::AUDIO_ENABLED,
            TextId::WhatYouHear,
            TextId::Audio,
        ),
        (
            "gain",
            SettingId::MIC_GAIN_PERCENT,
            SettingId::MIC_ENABLED,
            TextId::WhatYouSay,
            TextId::Microphone,
        ),
    ];
    let has_audio = levels
        .iter()
        .any(|(_, level, on, ..)| remote.u32(*level).is_some() || remote.bool(*on).is_some());
    if !has_audio {
        return lens_unavailable(ui, rect, TextId::AudioUnavailable);
    }
    let mut area = rect;
    let notice = area.take_bottom(NOTICE_LINE);
    let columns = area.columns::<2>(GUTTER);
    for ((key, level, on, caption, switch), mut column) in levels.into_iter().zip(columns) {
        let title = column.take_top(LEVEL_CAPTION);
        ui.label(title, TextRole::BodyStrong, Align::Center, ui.tr(caption));
        let switch_row = column.take_bottom(CONTROL);
        column.take_bottom(theme.gap);
        column.take_top(theme.gap);
        if let Some(mut value) = remote.bool(on) {
            let width = LEVEL_SWITCH.min(switch_row.w);
            let rect = Rect::new(
                switch_row.center().x - width * 0.5,
                switch_row.y,
                width,
                switch_row.h,
            );
            let key = format!("{key}_on");
            if ui
                .drop_toggle(&key, rect, Some(ui.tr(switch)), &mut value)
                .changed
            {
                remote.edit(on, SettingValue::Bool(value));
            }
        }
        if let (Some(percent), Some((min, max, step))) =
            (remote.u32(level), remote.u32_range(level))
        {
            let enabled = remote.bool(on).unwrap_or(true);
            let diameter = column.w.min(column.h).min(LEVEL_DROP);
            let drop = Rect::new(
                column.center().x - diameter * 0.5,
                column.center().y - diameter * 0.5,
                diameter,
                diameter,
            );
            let mut value = percent as f32;
            let readout = format!("{percent} %");
            let max = max as f32;
            if ui
                .level_drop(
                    key,
                    drop,
                    &readout,
                    &mut value,
                    max,
                    100.0,
                    step.max(1) as f32,
                    enabled,
                )
                .changed
            {
                let percent = (value.round() as u32).max(min);
                remote.edit(level, SettingValue::U32(percent));
            }
        }
    }
    notice_line(ui, notice, remote.notice());
}

// ----------------------------------------------------- Settings (lens)

/// Eyebrow line over the appearance drops.
const SECTION_HEAD: f32 = 36.0;
/// Appearance drops with their names.
const APPEARANCE_DROPS: f32 = 150.0;
/// Width of the controls on the right of the Settings rows.
const SETTINGS_CONTROL: f32 = 540.0;
/// Width of the safeguards switch: narrower than the other controls so its
/// long name fits in every language.
const SAFEGUARDS_CONTROL: f32 = 300.0;
/// Width of the hour format selection beside the watch hand.
const CLOCK_FORMAT_W: f32 = 188.0;

/// Settings in «Gota» (HUD-8): the appearances as real drops, then one row
/// per setting with its control on the right. The hand and the hour format
/// of the watch share a row; the hint about B is the hold time's help.
fn settings_screen(
    ui: &mut Ui<'_>,
    rect: Rect,
    model: &mut MenuModel,
    actions: &mut ScreenActions,
) {
    let theme = *ui.theme();
    let mut area = rect;

    let head = area.take_top(SECTION_HEAD);
    ui.label(
        head,
        TextRole::Eyebrow,
        Align::Start,
        ui.tr(TextId::Appearance),
    );
    let version = format!("{} {}", ui.tr(TextId::Version), env!("CARGO_PKG_VERSION"));
    ui.label(head, TextRole::Dim, Align::End, &version);
    actions.appearance_changed |= ui
        .appearance_drops(
            "appearance",
            area.take_top(APPEARANCE_DROPS),
            &mut model.appearance,
        )
        .changed;
    area.take_top(theme.gap);
    ui.rule(area.take_top(RULE));
    area.take_top(theme.gap);

    // The optional safeguards row (MB-4) shares the page: when the PC has the
    // setting the rows squeeze together (never taller than FIELD_ROW).
    let safeguards = model.remote.bool(SettingId::CONTROLLER_SAFEGUARDS);
    let rows = 5.0 + f32::from(u8::from(safeguards.is_some()));
    let field_row = (area.h / rows).min(FIELD_ROW);
    // Selections are CONTROL tall, centered in their row.
    let inset = (field_row - CONTROL) * 0.5;
    let row = area.take_top(field_row);
    let slot = ui.field_row(row, ui.tr(TextId::Language), None, SETTINGS_CONTROL);
    let names = LANGUAGES.map(Language::native_name);
    let mut language = usize::from(model.language == Language::Spanish);
    if ui
        .liquid_select("language", slot.inset_xy(0.0, inset), &names, &mut language)
        .changed
    {
        model.choose_language(LANGUAGES.get(language).copied());
        actions.language_changed = true;
    }

    let row = area.take_top(field_row);
    let help = ui.tr(TextId::HoldStickToToggle);
    let slot = ui.field_row(
        row,
        ui.tr(TextId::MenuHoldTime),
        Some(help),
        SETTINGS_CONTROL,
    );
    let readout = format!("{:.1} s", model.hold_seconds);
    actions.hold_changed |= ui
        .liquid_slider(
            "hold",
            slot,
            &readout,
            &mut model.hold_seconds,
            MenuHold::MIN_SECONDS,
            MenuHold::MAX_SECONDS,
            0.5,
        )
        .changed;

    let row = area.take_top(field_row);
    let slot = ui.field_row(row, ui.tr(TextId::WatchShow), None, SETTINGS_CONTROL);
    let shows = [
        ui.tr(TextId::WatchOnLook),
        ui.tr(TextId::WatchAlways),
        ui.tr(TextId::WatchNever),
    ];
    actions.watch_changed |= ui
        .liquid_select(
            "watch",
            slot.inset_xy(0.0, inset),
            &shows,
            &mut model.watch_mode,
        )
        .changed;

    let row = area.take_top(field_row);
    let mut slot = ui.field_row(
        row,
        ui.tr(TextId::WatchHandAndFormat),
        None,
        SETTINGS_CONTROL,
    );
    let format = slot.take_right(CLOCK_FORMAT_W);
    slot.take_right(theme.gap);
    let hands = [ui.tr(TextId::HandLeft), ui.tr(TextId::HandRight)];
    actions.watch_changed |= ui
        .liquid_select(
            "watch_hand",
            slot.inset_xy(0.0, inset),
            &hands,
            &mut model.watch_hand,
        )
        .changed;
    actions.watch_changed |= ui
        .liquid_select(
            "clock",
            format.inset_xy(0.0, inset),
            &["24 h", "12 h"],
            &mut model.clock,
        )
        .changed;

    let row = area.take_top(field_row);
    let help = ui.tr(TextId::ReduceMotionHelp);
    let slot = ui.field_row(
        row,
        ui.tr(TextId::ReduceMotion),
        Some(help),
        SETTINGS_CONTROL,
    );
    actions.motion_changed |= ui
        .drop_toggle("reduce_motion", slot, None, &mut model.reduce_motion)
        .changed;

    // Hold a controller the headset loses sight of (MB-4). Only when the PC
    // has the setting (no capability bit: an older server just lacks the id).
    if let Some(mut value) = safeguards {
        let row = area.take_top(field_row);
        let help = ui.tr(TextId::ControllerSafeguardsHelp);
        let slot = ui.field_row(
            row,
            ui.tr(TextId::ControllerSafeguards),
            Some(help),
            SAFEGUARDS_CONTROL,
        );
        if ui
            .drop_toggle("controller_safeguards", slot, None, &mut value)
            .changed
        {
            model
                .remote
                .edit(SettingId::CONTROLLER_SAFEGUARDS, SettingValue::Bool(value));
        }
    }

    if area.h >= field_row {
        let row = area.take_top(field_row);
        let slot = ui.field_row(row, ui.tr(TextId::WatchLayout), None, SETTINGS_CONTROL);
        let layouts = [
            ui.tr(TextId::WatchLayoutStandard),
            ui.tr(TextId::WatchLayoutMusic),
            ui.tr(TextId::WatchLayoutRecording),
            ui.tr(TextId::WatchLayoutCompact),
        ];
        actions.watch_changed |= ui
            .liquid_select(
                "watch_layout",
                slot.inset_xy(0.0, inset),
                &layouts,
                &mut model.watch_layout,
            )
            .changed;
    }
}

/// The Brightness sub-tab of Settings (brightness plan): one slider for
/// the VR world, the monitor and the keyboard, and a reset. This menu and
/// the watch never dim, so the slider can always be found again.
fn brightness_screen(
    ui: &mut Ui<'_>,
    rect: Rect,
    model: &mut MenuModel,
    actions: &mut ScreenActions,
) {
    let theme = *ui.theme();
    let mut area = rect;

    let row = area.take_top(FIELD_ROW);
    let help = ui.tr(TextId::VrBrightnessHelp);
    let slot = ui.field_row(
        row,
        ui.tr(TextId::VrBrightness),
        Some(help),
        SETTINGS_CONTROL,
    );
    let readout = format!("{:.0} %", model.brightness);
    actions.brightness_changed |= ui
        .liquid_slider(
            "brightness",
            slot,
            &readout,
            &mut model.brightness,
            Brightness::MIN_PERCENT,
            Brightness::MAX_PERCENT,
            Brightness::STEP_PERCENT,
        )
        .changed;

    area.take_top(theme.gap);
    let mut row = area.take_top(CONTROL);
    let reset = row.take_right(BRIGHTNESS_RESET_W);
    let full = Brightness::default().percent();
    if ui
        .liquid_button(
            "brightness_reset",
            reset,
            ui.tr(TextId::ResetBrightness),
            false,
        )
        .clicked
        && model.brightness != full
    {
        model.brightness = full;
        actions.brightness_changed = true;
    }

    area.take_top(theme.gap * 2.0);
    ui.rule(area.take_top(RULE));
    area.take_top(theme.gap);
    let note = area.take_top(FIELD_ROW);
    ui.paragraph(note, TextRole::Dim, ui.tr(TextId::BrightnessKeepsMenu));
}

/// Width of the Brightness sub-tab's reset button.
const BRIGHTNESS_RESET_W: f32 = 220.0;

// --------------------------------------------------------- PC (lens)

/// Width of the PC screen's left column, where the core sits.
const PC_CORE: f32 = 300.0;
/// Height of a PC pill and of the bottom row.
const PC_PILL: f32 = 76.0;
const PC_BAR: f32 = 64.0;
/// Width of the bottom row's toggle and of its buttons.
const PC_TOGGLE: f32 = 440.0;
const PC_BUTTON: f32 = 220.0;

/// The session reached the PC (also while it waits for a stream).
pub(crate) fn established(status: &MenuStatus) -> bool {
    matches!(
        status,
        MenuStatus::Connection(status) if matches!(
            status.phase,
            ConnectionPhase::SyncingClock
                | ConnectionPhase::WaitingForStream
                | ConnectionPhase::Streaming
        )
    )
}

/// The lens's PC screen (HUD-6): Connect and Connection in one. On the
/// left, the liquid core with the state, the PC and the round trip; on the
/// right, the PCs on the network as pills; at the bottom, «Connect at
/// startup», Manual IP and Connect or Disconnect.
fn pc_screen(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut area = rect;
    let mut bar = area.take_bottom(PC_BAR);
    area.take_bottom(theme.gap * 2.0);
    let mut left = area.take_left(PC_CORE);
    area.take_left(theme.gap * 3.0);
    let view = describe(&model.status);

    // The core.
    let core = left.take_top(PC_CORE);
    let connected = established(&model.status) && model.connect.target.is_some();
    let (overline, title, caption) = match model.connect.target {
        Some(endpoints) => {
            let address = endpoints.control.ip().to_string();
            let name = model.connect.name_of(endpoints).map(str::to_owned);
            let overline = if connected {
                ui.tr(TextId::PcConnectedShort).to_owned()
            } else {
                status_state(ui, &view).to_owned()
            };
            let caption = match (connected, model.stats.round_trip_ms, &model.status) {
                (true, Some(ms), _) => format!("{ms:.1} ms {}", ui.tr(TextId::RoundTripShort)),
                (false, _, MenuStatus::Connection(status)) if status.attempt > 1 => {
                    format!("{} {}", ui.tr(TextId::Attempt), status.attempt)
                }
                _ if name.is_some() => address.clone(),
                _ => String::new(),
            };
            (overline, name.unwrap_or(address), caption)
        }
        None => match model.connect.remembered {
            Some(endpoints) => {
                let address = endpoints.control.ip().to_string();
                let name = model.connect.name_of(endpoints).map(str::to_owned);
                let caption = if name.is_some() {
                    address.clone()
                } else {
                    ui.tr(TextId::PickAPc).to_owned()
                };
                (
                    ui.tr(TextId::NotConnected).to_owned(),
                    name.unwrap_or(address),
                    caption,
                )
            }
            None => (
                ui.tr(TextId::NotConnected).to_owned(),
                ui.tr(TextId::NoPc).to_owned(),
                ui.tr(TextId::PickAPc).to_owned(),
            ),
        },
    };
    ui.liquid_core(core, &overline, &title, &caption);
    // Under the core: back to the pairing page, or forget a paired PC.
    if model.pairing.view.phase.needs_attention() {
        let button = left.take_bottom(PC_BAR);
        if ui
            .liquid_button("pair_page", button, ui.tr(TextId::Pair), true)
            .clicked
        {
            model.pairing.dismissed = false;
        }
        left.take_bottom(theme.gap);
    } else if model.pairing.view.stored {
        let button = left.take_bottom(PC_BAR);
        let label = ui.tr(forget_label(&model.pairing));
        if ui.liquid_button("forget", button, label, false).clicked {
            press_forget(&mut model.pairing, actions);
        }
        let line = left.take_bottom(32.0);
        ui.label(
            line,
            TextRole::Dim,
            Align::Center,
            ui.tr(TextId::PairedWithPc),
        );
        left.take_bottom(theme.gap);
    }
    if let Some((_, message)) = &view.notice {
        left.take_top(theme.gap * 2.0);
        let text = message_text(ui, message);
        ui.paragraph(left, TextRole::Dim, &text);
    }

    // The PCs on the network.
    let eyebrow = area.take_top(32.0);
    ui.label(
        eyebrow,
        TextRole::Eyebrow,
        Align::Start,
        ui.tr(TextId::PcsOnNetwork),
    );
    area.take_top(theme.gap);
    if model.connect.servers.is_empty() {
        let line = area.take_top(40.0);
        ui.label(
            line,
            TextRole::Body,
            Align::Start,
            ui.tr(TextId::StateSearching),
        );
        ui.paragraph(area, TextRole::Dim, ui.tr(TextId::NoPcsFound));
    } else {
        let fits = ((area.h + theme.gap) / (PC_PILL + theme.gap)).floor() as usize;
        let mut chosen = None;
        for (index, server) in model.connect.servers.iter().take(fits).enumerate() {
            let row = area.take_top(PC_PILL);
            area.take_top(theme.gap);
            let target = model.connect.target == Some(server.endpoints);
            let here = target && connected;
            let (status, tone) = if here {
                (ui.tr(TextId::PcConnectedShort), Some(theme.accent))
            } else if target {
                (status_state(ui, &view), Some(theme.text_dim))
            } else if server.protocol.is_none() {
                (ui.tr(TextId::ServerIncompatible), Some(theme.warning))
            } else if server.busy {
                (ui.tr(TextId::ServerBusyShort), Some(theme.warning))
            } else {
                (ui.tr(TextId::PcAvailable), None)
            };
            let address = server.endpoints.control.ip();
            let subtitle = match server.protocol {
                Some(version) => format!(
                    "{address} · {} {}.{}",
                    ui.tr(TextId::Protocol),
                    version.major,
                    version.minor
                ),
                None => address.to_string(),
            };
            let pill = Pill {
                title: &server.name,
                subtitle: Some(&subtitle),
                status,
                tone,
            };
            let enabled = server.protocol.is_some();
            let key = format!("pc_{index}");
            if ui.liquid_pill(&key, row, pill, here, enabled).clicked && !target {
                chosen = Some(ConnectRequest {
                    endpoints: server.endpoints,
                    server_id: Some(server.server_id),
                });
            }
        }
        actions.connect = actions.connect.or(chosen);
    }

    // Connect at startup, Manual IP, Connect or Disconnect.
    let toggle = bar.take_left(PC_TOGGLE.min(bar.w * 0.45));
    actions.autoconnect_changed |= ui
        .drop_toggle(
            "autoconnect",
            toggle,
            Some(ui.tr(TextId::AutoConnect)),
            &mut model.connect.autoconnect,
        )
        .changed;
    let has_main = model.connect.target.is_some() || model.connect.remembered.is_some();
    let main = has_main.then(|| {
        let rect = bar.take_right(PC_BUTTON);
        bar.take_right(theme.gap);
        rect
    });
    let manual = bar.take_right(PC_BUTTON);
    if ui
        .liquid_button("manual", manual, ui.tr(TextId::ManualIp), false)
        .clicked
    {
        model.connect.manual = Some(String::new());
        model.connect.manual_invalid = false;
    }
    if let Some(main) = main {
        if model.connect.target.is_some() {
            actions.disconnect |= ui
                .liquid_button("disconnect", main, ui.tr(TextId::Disconnect), false)
                .clicked;
        } else if let Some(remembered) = model.connect.remembered {
            if ui
                .liquid_button("reconnect", main, ui.tr(TextId::Connect), true)
                .clicked
            {
                actions.connect = Some(ConnectRequest {
                    endpoints: remembered,
                    server_id: model.connect.remembered_id,
                });
            }
        }
    }
}

/// The state in a word or two, for the core and the pill of a PC that is
/// not connected («Connecting…», «Not connected»). The header says it in
/// full and the note under the core says why.
fn status_state(ui: &Ui<'_>, view: &StatusView) -> &'static str {
    match (view.tone, view.title) {
        (_, TextId::StateNotPaired) => ui.tr(TextId::StateNotPaired),
        (Tone::Warning, _) => ui.tr(TextId::NotConnected),
        (Tone::Good, _) => ui.tr(TextId::PcConnectedShort),
        (Tone::Neutral, TextId::StateWaitingForStream) => ui.tr(TextId::PcConnectedShort),
        (Tone::Neutral, title) => ui.tr(title),
    }
}

// ------------------------------------------------------ Pulso (lens)

/// Pulso's cluster box and wave height.
const PULSO_CLUSTER: (f32, f32) = (470.0, 440.0);
const PULSO_WAVE: f32 = 280.0;
const PULSO_LINE: f32 = 32.0;

/// Where Pulso's pieces go in `rect`: the cluster, the wave, the p95 line
/// and the line with the video details.
fn pulso_layout(theme: &Theme, rect: Rect) -> (Rect, Rect, Rect, Rect) {
    let mut area = rect;
    let cluster = area.take_left(PULSO_CLUSTER.0);
    area.take_left(theme.gap * 2.0);
    let cluster = Rect::new(
        cluster.x,
        cluster.y + ((cluster.h - PULSO_CLUSTER.1) * 0.5).max(0.0),
        cluster.w,
        PULSO_CLUSTER.1.min(cluster.h),
    );
    let block = PULSO_WAVE + 6.0 + PULSO_LINE * 2.0;
    let top = area.y + ((area.h - block) * 0.5).max(0.0);
    let wave = Rect::new(area.x, top, area.w, PULSO_WAVE);
    let p95 = Rect::new(wave.x + 8.0, wave.bottom() + 6.0, wave.w - 8.0, PULSO_LINE);
    let details = Rect::new(p95.x, p95.bottom(), p95.w, PULSO_LINE);
    (cluster, wave, p95, details)
}

/// The figures of Pulso's drops: latency, frames, round trip, late.
fn pulso_figures(stats: &StatsView) -> [String; 4] {
    let dash = || "-".to_owned();
    [
        stats
            .latency_ms
            .map_or_else(dash, |(p50, _)| format!("{p50:.0}")),
        stats
            .frames_per_second
            .map_or_else(dash, |fps| format!("{fps:.0}")),
        stats
            .round_trip_ms
            .map_or_else(dash, |ms| format!("{ms:.1} ms")),
        stats.late_frames.to_string(),
    ]
}

/// The p95 line under the wave and the video details under it.
fn pulso_lines(ui: &Ui<'_>, model: &MenuModel) -> (String, String) {
    let stats = &model.stats;
    let window = ui.tr(TextId::LastFortyFiveSeconds);
    let p95 = match stats.latency_ms {
        Some((_, p95)) => format!("{window} · p95 {p95:.0} ms"),
        None => window.to_owned(),
    };
    let mut details = Vec::new();
    if let Some((width, height)) = stats.resolution {
        details.push(format!("{width} × {height}"));
    }
    if let Some(codec) = stats.codec {
        details.push(codec.to_owned());
    }
    if let MenuStatus::Connection(status) = &model.status {
        if let Some(version) = status.negotiated {
            details.push(format!(
                "{} {}.{}",
                ui.tr(TextId::Protocol),
                version.major,
                version.minor
            ));
        }
    }
    (p95, details.join(" · "))
}

/// [`stats_live_regions`] for Pulso in `rect`.
fn pulso_live_regions(
    theme: &Theme,
    rect: Rect,
    model: &MenuModel,
    before: &StatsView,
) -> Vec<Rect> {
    if model.stats.resolution.is_none() {
        return Vec::new();
    }
    let (cluster, wave, p95_line, details_line) = pulso_layout(theme, rect);
    let figures = snail_ui::drop_cluster_figures(theme, cluster, 3);
    let mut regions: Vec<Rect> = pulso_figures(&model.stats)
        .iter()
        .zip(pulso_figures(before).iter())
        .zip(figures)
        .filter(|((now, was), _)| now != was)
        .map(|(_, region)| region)
        .collect();
    regions.push(snail_ui::latency_wave_plot(wave));
    let lines_changed = |a: &StatsView, b: &StatsView| {
        let p95_text = |stats: &StatsView| stats.latency_ms.map(|(_, p95)| format!("{p95:.0}"));
        p95_text(a) != p95_text(b) || a.resolution != b.resolution || a.codec != b.codec
    };
    if lines_changed(&model.stats, before) {
        regions.push(p95_line);
        regions.push(details_line);
    }
    regions
}

/// The lens's Pulso screen (HUD-6): the cluster with the latency and its
/// satellites, the wave of the last 45 s with the p95 under it. Only the
/// wave and the figures change while it is open; see [`stats_live_regions`].
fn pulso_screen(ui: &mut Ui<'_>, rect: Rect, model: &MenuModel) {
    let theme = *ui.theme();
    if model.stats.resolution.is_none() {
        let mut area = rect.inset_xy(0.0, theme.gap * 2.0);
        let line = area.take_top(48.0);
        ui.label(
            line,
            TextRole::BodyStrong,
            Align::Start,
            ui.tr(TextId::NoVideoYet),
        );
        ui.paragraph(
            Rect::new(area.x, area.y, area.w.min(620.0), area.h),
            TextRole::Dim,
            ui.tr(TextId::PulseWaitsForVideo),
        );
        return;
    }
    let (cluster, wave, p95_line, details_line) = pulso_layout(&theme, rect);
    let [latency, frames, round_trip, late] = pulso_figures(&model.stats);
    ui.drop_cluster(
        cluster,
        ClusterDrop {
            value: &latency,
            caption: ui.tr(TextId::MsOfLatency),
        },
        &[
            ClusterDrop {
                value: &frames,
                caption: ui.tr(TextId::FramesPerSecondShort),
            },
            ClusterDrop {
                value: &round_trip,
                caption: ui.tr(TextId::RoundTripShort),
            },
            ClusterDrop {
                value: &late,
                caption: ui.tr(TextId::LateShort),
            },
        ],
    );
    let samples = model.latency_history.samples();
    ui.latency_wave(wave, &samples, LATENCY_WINDOW);
    let (p95, details) = pulso_lines(ui, model);
    ui.label(p95_line, TextRole::Dim, Align::Start, &p95);
    ui.label(details_line, TextRole::Dim, Align::Start, &details);
}

// ------------------------------------------------------------------- Body

/// Estimated full-body trackers on the PC (protocol v0.16, `BODY_V1`):
/// the tracker set (setting 24), calibration and the body settings 25–28.
fn body_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    use snail_protocol::BodyRequest;

    let theme = *ui.theme();
    let unavailable = match model.remote.availability(&model.status) {
        RemoteAvailability::Ready => None,
        RemoteAvailability::NotConnected => Some(TextId::ConnectToChangeSettings),
        RemoteAvailability::PcTooOld => Some(TextId::PcTooOldForSettings),
        RemoteAvailability::Loading => Some(TextId::LoadingSettings),
    };
    if let Some(text) = unavailable {
        unavailable_card(ui, rect, text);
        return;
    }
    let body = model.remote.settings.body.clone();
    let Some(tracking) = model
        .remote
        .choice(SettingId::BODY_TRACKING)
        .filter(|_| body.available)
    else {
        unavailable_card(ui, rect, TextId::BodyUnavailable);
        return;
    };
    let mut area = rect;

    heading(ui, area.take_top(LABEL), TextId::BodyTrackers, None);
    let names = [ui.tr(TextId::Off), "3", "6", "8"];
    let mut selected = usize::from(tracking).min(names.len() - 1);
    if ui
        .segmented(
            "body_trackers",
            area.take_top(CONTROL),
            &names,
            &mut selected,
        )
        .changed
    {
        if let Ok(selected) = u8::try_from(selected) {
            model
                .remote
                .edit(SettingId::BODY_TRACKING, SettingValue::Enum(selected));
        }
    }
    area.take_top(theme.gap * 2.0);

    let toast = area.take_bottom(area.h.min(56.0));
    if let Some((kind, text)) = body_notice(&model.remote, &body) {
        ui.toast(toast, kind, ui.tr(text));
    }
    if selected == 0 {
        let hint = area.take_top(LABEL * 2.0);
        ui.paragraph(hint, TextRole::Dim, ui.tr(TextId::BodyOffHint));
        return;
    }

    // State: calibrated, height, posture, trackers the game receives.
    if let Some(status) = body.status {
        let calibrated = ui.tr(if status.calibrated {
            TextId::BodyCalibrated
        } else {
            TextId::BodyNotCalibrated
        });
        let mut line = calibrated.to_owned();
        if status.height_mm > 0 {
            line.push_str(&format!(
                " · {:.2} m",
                f32::from(status.height_mm) / 1_000.0
            ));
        }
        if let Some(posture) = posture_text(status.posture) {
            line.push_str(" · ");
            line.push_str(ui.tr(posture));
        }
        line.push_str(&format!(" · {}/{}", status.publishing, status.trackers));
        ui.label(area.take_top(LABEL), TextRole::Body, Align::Start, &line);
    } else {
        area.take_top(LABEL);
    }
    area.take_top(theme.gap);

    // Calibrate (3 s countdown on the headset first), floor, feet.
    let busy = body.pending.is_some();
    let calibrating = body
        .status
        .and_then(|status| status.calibrating_percent)
        .filter(|_| model.body_countdown.is_none());
    let calibrate_text = match (model.body_countdown, calibrating) {
        (Some(countdown), _) => TextId::BodyCalibrateIn.with(ui.language(), countdown.shown),
        (None, Some(percent)) => format!("{} {percent} %", ui.tr(TextId::BodyCalibrating)),
        (None, None) => ui.tr(TextId::BodyCalibrate).to_owned(),
    };
    let [calibrate, floor, feet] = area.take_top(CONTROL).columns::<3>(theme.padding);
    if ui
        .primary_button("body_calibrate", calibrate, &calibrate_text)
        .clicked
    {
        if model.body_countdown.is_some() {
            actions.body_cancel = true;
        } else if !busy {
            actions.body_calibrate = true;
        }
    }
    if ui
        .button("body_floor", floor, ui.tr(TextId::BodySetFloor))
        .clicked
        && !busy
    {
        actions.body_request = Some(BodyRequest::RecenterFloor);
    }
    if ui
        .button("body_feet", feet, ui.tr(TextId::BodyResetFeet))
        .clicked
        && !busy
    {
        actions.body_request = Some(BodyRequest::ResetFeet);
    }
    area.take_top(theme.gap);
    let hint = if model.body_countdown.is_some() || calibrating.is_some() {
        TextId::BodyCalibrateHint
    } else {
        TextId::BodyGestureHint
    };
    ui.label(
        area.take_top(LABEL),
        TextRole::Dim,
        Align::Start,
        ui.tr(hint),
    );
    area.take_top(theme.gap * 2.0);

    // Height (the slider's lowest notch is "Auto": from the calibration) and smoothing.
    let remote = &mut model.remote;
    let [height_rect, smoothing_rect] = area.take_top(SLIDER).columns::<2>(theme.padding);
    if let (Some(cm), Some((_, max, _))) = (
        remote.u32(SettingId::BODY_HEIGHT_CM),
        remote.u32_range(SettingId::BODY_HEIGHT_CM),
    ) {
        let auto_notch = snail_protocol::BODY_HEIGHT_MIN_CM - 1;
        let mut value = if cm == 0 { auto_notch } else { cm } as f32;
        let text = if cm == 0 {
            ui.tr(TextId::Auto).to_owned()
        } else {
            format!("{cm} cm")
        };
        if ui
            .slider(
                "body_height",
                height_rect,
                ui.tr(TextId::BodyHeight),
                &text,
                &mut value,
                auto_notch as f32,
                max as f32,
                1.0,
            )
            .changed
        {
            let cm = value.round() as u32;
            let cm = if cm <= auto_notch { 0 } else { cm };
            remote.edit(SettingId::BODY_HEIGHT_CM, SettingValue::U32(cm));
        }
    }
    percent_slider(
        ui,
        remote,
        "body_smoothing",
        smoothing_rect,
        SettingId::BODY_SMOOTHING_PERCENT,
        TextId::BodySmoothing,
    );
    area.take_top(theme.gap);

    let [step_rect, mut sit_rect] = area.take_top(LABEL + CONTROL).columns::<2>(theme.padding);
    percent_slider(
        ui,
        remote,
        "body_step",
        step_rect,
        SettingId::BODY_STEP_LENGTH_PERCENT,
        TextId::BodyStepLength,
    );
    if let Some(mode) = remote.choice(SettingId::BODY_SIT_MODE) {
        ui.label(
            sit_rect.take_top(LABEL),
            TextRole::Dim,
            Align::Start,
            ui.tr(TextId::BodyPosture),
        );
        let names = [
            ui.tr(TextId::Auto),
            ui.tr(TextId::PostureSitting),
            ui.tr(TextId::PostureStanding),
        ];
        let mut selected = usize::from(mode).min(names.len() - 1);
        if ui
            .segmented(
                "body_sit",
                sit_rect.take_top(CONTROL),
                &names,
                &mut selected,
            )
            .changed
        {
            if let Ok(selected) = u8::try_from(selected) {
                remote.edit(SettingId::BODY_SIT_MODE, SettingValue::Enum(selected));
            }
        }
    }
}

/// A `U32` percent setting as a slider, when the PC lists it.
fn percent_slider(
    ui: &mut Ui<'_>,
    remote: &mut super::model::RemoteControls,
    key: &str,
    rect: Rect,
    id: SettingId,
    label: TextId,
) {
    let (Some(percent), Some((min, max, step))) = (remote.u32(id), remote.u32_range(id)) else {
        return;
    };
    let mut value = percent as f32;
    let text = format!("{percent} %");
    if ui
        .slider(
            key,
            rect,
            ui.tr(label),
            &text,
            &mut value,
            min as f32,
            max as f32,
            step.max(1) as f32,
        )
        .changed
    {
        remote.edit(id, SettingValue::U32(value.round() as u32));
    }
}

fn posture_text(posture: snail_protocol::BodyPosture) -> Option<TextId> {
    use snail_protocol::BodyPosture;
    match posture {
        BodyPosture::Unknown => None,
        BodyPosture::Standing => Some(TextId::PostureStanding),
        BodyPosture::Crouching => Some(TextId::PostureCrouching),
        BodyPosture::Sitting => Some(TextId::PostureSitting),
        BodyPosture::Lying => Some(TextId::PostureLying),
    }
}

/// Settings being applied first, then how the last body request ended,
/// then the last settings answer.
pub(crate) fn body_notice(
    remote: &super::model::RemoteControls,
    body: &crate::remote_settings::RemoteBody,
) -> Option<(ToastKind, TextId)> {
    use snail_protocol::{BodyRequest, BodyResult};
    if remote.has_edits() || remote.settings.pending.is_some() {
        return remote.notice();
    }
    let outcome = body.last_outcome.filter(|_| body.pending.is_none());
    let from_body = outcome.and_then(|outcome| match (outcome.request, outcome.result) {
        (_, BodyResult::Off) => Some((ToastKind::Warning, TextId::BodyIsOff)),
        (_, BodyResult::Busy) => Some((ToastKind::Warning, TextId::BodyBusy)),
        (BodyRequest::Calibrate, BodyResult::Done) => {
            Some((ToastKind::Info, TextId::BodyCalibrationDone))
        }
        (BodyRequest::Calibrate, BodyResult::Failed) => {
            Some((ToastKind::Error, TextId::BodyCalibrationFailed))
        }
        (BodyRequest::RecenterFloor, BodyResult::Done) => {
            Some((ToastKind::Info, TextId::BodyFloorDone))
        }
        (BodyRequest::RecenterFloor, BodyResult::Failed) => {
            Some((ToastKind::Warning, TextId::BodyFloorFailed))
        }
        (BodyRequest::ResetFeet, BodyResult::Done) => Some((ToastKind::Info, TextId::BodyFeetDone)),
        (BodyRequest::ResetFeet, BodyResult::Failed) => {
            Some((ToastKind::Warning, TextId::BodyIsOff))
        }
        // The Meta texts arrive with its menu pages.
        (_, BodyResult::Report) | (BodyRequest::Status, _) | (BodyRequest::ResetCalibration, _) => {
            None
        }
    });
    from_body.or_else(|| remote.notice())
}

// ------------------------------------------------------------------ Stats

/// Height of a row of the Stats page, and of its «no video» line.
const STATS_ROW: f32 = 52.0;
const STATS_NO_VIDEO: f32 = 48.0;

fn stats_page(ui: &mut Ui<'_>, rect: Rect, model: &MenuModel) {
    let theme = *ui.theme();
    ui.card(rect);
    if model.stats.resolution.is_none() {
        let line = rect.inset(theme.padding).take_top(STATS_NO_VIDEO);
        ui.label(
            line,
            TextRole::BodyStrong,
            Align::Start,
            ui.tr(TextId::NoVideoYet),
        );
    }
    let rows = stats_rows(&model.stats, &model.status);
    for ((label, value), row) in rows
        .into_iter()
        .zip(stats_row_rects(&theme, rect, &model.stats))
    {
        ui.label(row, TextRole::Dim, Align::Start, ui.tr(label));
        ui.label(row, TextRole::Body, Align::End, &value);
    }
}

/// Rows of the Stats page in the card `rect`, under the «no video» line
/// when there is none.
fn stats_row_rects(theme: &Theme, rect: Rect, stats: &StatsView) -> [Rect; 7] {
    let mut inner = rect.inset(theme.padding);
    if stats.resolution.is_none() {
        inner.take_top(STATS_NO_VIDEO);
    }
    std::array::from_fn(|_| inner.take_top(STATS_ROW))
}

/// What changes on the open Stats page after a stats sample, when the
/// numbers go from `before` to the model's and the latency history got a
/// new sample. `None` when the page itself changes (video appeared or went
/// away) or is not shown, so the caller repaints everything.
///
/// - Lens (Pulso): the wave's plot, and the figures and lines whose text
///   changed. The liquid and the captions stay.
/// - Flat panel: the value cells whose text changed. The value is
///   right-aligned in the right half of its row.
pub(crate) fn stats_live_regions(
    theme: &Theme,
    bounds: Rect,
    model: &MenuModel,
    before: &StatsView,
) -> Option<Vec<Rect>> {
    let stats = &model.stats;
    if model.current_tab() != Tab::Stats
        || stats.resolution.is_some() != before.resolution.is_some()
    {
        return None;
    }
    let rect = page_area(theme, model.rocio, bounds);
    if model.rocio {
        return Some(pulso_live_regions(theme, rect, model, before));
    }
    let now = stats_rows(stats, &model.status);
    let was = stats_rows(before, &model.status);
    let rows = stats_row_rects(theme, rect, stats);
    Some(
        now.iter()
            .zip(&was)
            .zip(rows)
            .filter(|((now, was), _)| now.1 != was.1)
            .map(|(_, row)| Rect::new(row.center().x, row.y, row.w * 0.5, row.h))
            .collect(),
    )
}

/// Label and text of each row of the Stats page.
fn stats_rows(stats: &StatsView, status: &MenuStatus) -> [(TextId, String); 7] {
    let dash = || "—".to_owned();
    let protocol = match status {
        MenuStatus::Connection(status) => status
            .negotiated
            .map(|version| format!("{}.{}", version.major, version.minor)),
        _ => None,
    };
    [
        (
            TextId::VideoSize,
            stats
                .resolution
                .map_or_else(dash, |(width, height)| format!("{width} × {height}")),
        ),
        (TextId::Codec, stats.codec.map_or_else(dash, str::to_owned)),
        (
            TextId::FrameRate,
            stats
                .frames_per_second
                .map_or_else(dash, |fps| format!("{fps:.0}")),
        ),
        (
            TextId::Latency,
            stats.latency_ms.map_or_else(dash, |(p50, p95)| {
                format!("p50 {p50:.0} ms · p95 {p95:.0} ms")
            }),
        ),
        (TextId::LateFrames, stats.late_frames.to_string()),
        (
            TextId::RoundTrip,
            stats
                .round_trip_ms
                .map_or_else(dash, |ms| format!("{ms:.1} ms")),
        ),
        (TextId::Protocol, protocol.unwrap_or_else(dash)),
    ]
}

// ------------------------------------------------------------- Connection

fn connection_page(ui: &mut Ui<'_>, rect: Rect, status: &MenuStatus) {
    let theme = *ui.theme();
    let view = describe(status);
    ui.card(rect);
    let mut inner = rect.inset(theme.padding);
    let heading_rect = inner.take_top(40.0);
    ui.label(
        heading_rect,
        TextRole::Dim,
        Align::Start,
        ui.tr(TextId::TabConnection),
    );
    let title = inner.take_top(56.0);
    let color = tone_color(ui, view.tone);
    ui.label_colored(title, TextRole::Title, color, ui.tr(view.title));
    if let Some(server) = &view.server {
        let line = inner.take_top(40.0);
        ui.label(line, TextRole::Body, Align::Start, server);
    }
    if let Some((major, minor)) = view.protocol {
        let line = inner.take_top(36.0);
        let text = format!("{} {major}.{minor}", ui.tr(TextId::Protocol));
        ui.label(line, TextRole::Dim, Align::Start, &text);
    }
    if let MenuStatus::Connection(status) = status {
        if status.attempt > 0 {
            let line = inner.take_top(36.0);
            let text = format!("{} {}", ui.tr(TextId::Attempt), status.attempt);
            ui.label(line, TextRole::Dim, Align::Start, &text);
        }
    }
    if view.retrying {
        let line = inner.take_top(36.0);
        ui.label(
            line,
            TextRole::Dim,
            Align::Start,
            ui.tr(TextId::StateRetrying),
        );
    }
    if let Some((kind, message)) = &view.notice {
        inner.take_top(theme.gap * 2.0);
        let notice = inner.take_top(inner.h.min(112.0));
        let text = message_text(ui, message);
        ui.notice(notice, *kind, &text);
    }
}

// ---------------------------------------------------------------- General

/// Height of the appearance picker on the General page.
const PICKER: f32 = 124.0;
/// Width of the labels left of the watch selectors.
const WATCH_LABEL: f32 = 300.0;

fn general_page(ui: &mut Ui<'_>, rect: Rect, model: &mut MenuModel, actions: &mut ScreenActions) {
    let theme = *ui.theme();
    let mut inner = rect;

    // Language and the hold time of B, side by side.
    let mut top = inner.take_top(40.0 + CONTROL);
    let mut language = top.take_left(((top.w - theme.gap * 2.0) * 0.5).floor());
    top.take_left(theme.gap * 2.0);
    let label = language.take_top(40.0);
    ui.label(label, TextRole::Body, Align::Start, ui.tr(TextId::Language));
    let names = LANGUAGES.map(Language::native_name);
    let mut chosen = usize::from(model.language == Language::Spanish);
    if ui
        .segmented("language", language, &names, &mut chosen)
        .changed
    {
        model.choose_language(LANGUAGES.get(chosen).copied());
        actions.language_changed = true;
    }
    let hold_text = format!("{:.1} s", model.hold_seconds);
    let slider_height = theme.row_height * 1.3;
    let slider = Rect::new(top.x, top.bottom() - slider_height, top.w, slider_height);
    actions.hold_changed |= ui
        .slider(
            "hold",
            slider,
            ui.tr(TextId::MenuHoldTime),
            &hold_text,
            &mut model.hold_seconds,
            MenuHold::MIN_SECONDS,
            MenuHold::MAX_SECONDS,
            0.5,
        )
        .changed;
    inner.take_top(theme.gap * 1.5);

    // Appearance (BUB-8): each one shown as its own liquid.
    let label = inner.take_top(36.0);
    ui.label(
        label,
        TextRole::Body,
        Align::Start,
        ui.tr(TextId::Appearance),
    );
    actions.appearance_changed |= ui
        .appearance_picker("appearance", inner.take_top(PICKER), &mut model.appearance)
        .changed;
    inner.take_top(theme.gap * 1.5);

    // The controller watch (BUB-7): when, on which hand, hour format.
    let rows: [(&str, TextId, Vec<&str>); 3] = [
        (
            "watch",
            TextId::WatchShow,
            vec![
                ui.tr(TextId::WatchOnLook),
                ui.tr(TextId::WatchAlways),
                ui.tr(TextId::WatchNever),
            ],
        ),
        (
            "watch_hand",
            TextId::WatchHand,
            vec![ui.tr(TextId::HandLeft), ui.tr(TextId::HandRight)],
        ),
        ("clock", TextId::ClockFormat, vec!["24 h", "12 h"]),
    ];
    for (key, title, options) in rows {
        let mut row = inner.take_top(CONTROL);
        inner.take_top(theme.gap);
        let label = row.take_left(WATCH_LABEL);
        ui.label(label, TextRole::Body, Align::Start, ui.tr(title));
        let selected = match key {
            "watch" => &mut model.watch_mode,
            "watch_hand" => &mut model.watch_hand,
            _ => &mut model.clock,
        };
        actions.watch_changed |= ui.segmented(key, row, &options, selected).changed;
    }

    // VR brightness (brightness plan) shares the bottom row with Close.
    let mut bottom = inner.take_bottom(theme.row_height * 1.3);
    let close = bottom.take_left(320.0_f32.min(bottom.w * 0.4));
    let close = Rect::new(close.x, close.bottom() - 60.0, close.w, 60.0);
    actions.close |= ui
        .primary_button("close-button", close, ui.tr(TextId::Close))
        .clicked;
    bottom.take_left(theme.gap * 2.0);
    let readout = format!("{:.0} %", model.brightness);
    actions.brightness_changed |= ui
        .slider(
            "brightness",
            bottom,
            ui.tr(TextId::VrBrightness),
            &readout,
            &mut model.brightness,
            Brightness::MIN_PERCENT,
            Brightness::MAX_PERCENT,
            Brightness::STEP_PERCENT,
        )
        .changed;
}

#[cfg(test)]
mod tests;

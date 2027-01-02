//! Desktop mode on the headset (UX-11): the monitors the PC offers, the one
//! on screen, and the one the user picked in the menu.
//!
//! The network worker fills it from `SourceList` and `StreamStart.content`
//! and sends what the menu asks for as `SourceSelect`. Everything here is
//! plain state behind one short lock, safe to read from the render thread.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use snail_protocol::{PointerButtonId, SourceKind, TextInputAction};

const MAX_PENDING_POINTER_BUTTONS: usize = 32;
const MAX_PENDING_KEY_EVENTS: usize = 64;
const MAX_PENDING_TEXT_INPUT_EVENTS: usize = 64;

/// One monitor (or virtual app dashboard panel) of the PC.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DesktopMonitor {
    pub id: u32,
    pub kind: SourceKind,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
}

impl DesktopMonitor {
    /// True when this virtual source represents Standable's VR dashboard panel.
    pub(crate) fn is_standable(&self) -> bool {
        self.kind == SourceKind::Window && self.name.eq_ignore_ascii_case("Standable")
    }
}

/// One numbered workspace of the PC desktop (`WORKSPACES_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DesktopWorkspace {
    pub id: u16,
    pub windows: u8,
    /// Shown on some PC monitor.
    pub visible: bool,
    /// Shown on the focused PC monitor.
    pub focused: bool,
}

/// What the menu shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DesktopView {
    /// The connected PC can stream its desktop (`DESKTOP_V1`).
    pub available: bool,
    /// The connected PC supports compositing the desktop inside VR (`DESKTOP_OVERLAY_V1`).
    pub overlay_available: bool,
    /// The connected PC supports virtual keyboard events (`KEYBOARD_V1`).
    pub keyboard_available: bool,
    /// The connected PC supports virtual Xbox 360 gamepad input (`GAMEPAD_V1`).
    pub gamepad_available: bool,
    /// The connected PC lists and switches workspaces (`WORKSPACES_V1`).
    pub workspaces_available: bool,
    /// The PC's workspaces, ordered by id; empty when it cannot switch.
    pub workspaces: Vec<DesktopWorkspace>,
    pub monitors: Vec<DesktopMonitor>,
    /// Monitor on screen right now (`None` in immersive mode).
    pub showing: Option<u32>,
    /// Selected or active monitor ID (preserved across immersive overlay toggles).
    pub active_source: Option<u32>,
    /// Changes whenever anything above changes.
    pub revision: u64,
}

impl DesktopView {
    /// Returns Standable's virtual VR panel source when Standable tracking is active.
    pub(crate) fn standable_source(&self) -> Option<&DesktopMonitor> {
        self.monitors.iter().find(|m| m.is_standable())
    }

    /// True when the active monitor/overlay source is Standable's VR panel.
    pub(crate) fn is_standable_active(&self) -> bool {
        let active = self.showing.or(self.active_source);
        self.standable_source()
            .is_some_and(|s| active == Some(s.id))
    }
}

/// In-VR desktop overlay update to send to the PC (`DESKTOP_OVERLAY_V1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DesktopOverlayUpdate {
    pub visible: bool,
    pub source_id: u32,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub size: [f32; 2],
}

/// Remote text-field focus update received from the PC (`TEXT_INPUT_V1`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteTextInputState {
    pub session_id: u32,
    pub open: bool,
    pub multiline: bool,
    pub password: bool,
    pub text: String,
}

/// Outgoing edit event from the floating VR keyboard to the PC (`TEXT_INPUT_V1`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OutgoingTextInputEvent {
    pub session_id: u32,
    pub action: TextInputAction,
    pub text: String,
}

#[derive(Debug, Default)]
struct State {
    view: DesktopView,
    select: Option<u32>,
    pointer_available: bool,
    overlay_available: bool,
    keyboard_available: bool,
    text_input_available: bool,
    gamepad_available: bool,
    overlay_visible: bool,
    overlay_source_id: u32,
    session_generation: u64,
    pending_overlay_reliable: Option<DesktopOverlayUpdate>,
    pending_overlay_realtime: Option<DesktopOverlayUpdate>,
    pending_motion: Option<(u32, f32, f32)>,
    pending_buttons: VecDeque<(PointerButtonId, bool)>,
    pending_scroll: [f32; 2],
    pending_keys: VecDeque<(u16, bool)>,
    remote_text_input: Option<RemoteTextInputState>,
    pending_text_input_events: VecDeque<OutgoingTextInputEvent>,
    pending_gamepad_realtime: Option<snail_protocol::GamepadState>,
    pending_gamepad_reliable: Option<snail_protocol::GamepadState>,
    /// Layout-select code already requested this session.
    sent_layout: Option<u16>,
    /// Layout-select code waiting to be sent, ahead of any queued key.
    pending_layout: Option<u16>,
    /// Workspace-select code waiting to be sent; a newer pick replaces it.
    pending_workspace: Option<u16>,
}

/// Shared by the network worker and the menu.
#[derive(Clone, Debug, Default)]
pub(crate) struct DesktopHandle {
    state: Arc<Mutex<State>>,
    layer: crate::desktop_layer::DesktopLayerLink,
    games: crate::games::GamesHandle,
}

impl DesktopHandle {
    /// The native desktop layer stream (`DESKTOP_LAYER_V1`).
    pub(crate) fn layer(&self) -> &crate::desktop_layer::DesktopLayerLink {
        &self.layer
    }

    /// The PC's last VR games (`GAME_LAUNCHER_V1`).
    pub(crate) fn games(&self) -> &crate::games::GamesHandle {
        &self.games
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn change(&self, apply: impl FnOnce(&mut DesktopView)) {
        let mut state = self.lock();
        let before = state.view.clone();
        apply(&mut state.view);
        if state.view != before {
            state.view.revision = before.revision.wrapping_add(1);
        }
    }

    /// A session started; `available` when it negotiated `DESKTOP_V1`.
    pub(crate) fn begin_session(&self, available: bool) {
        {
            let mut state = self.lock();
            state.select = None;
            state.pointer_available = false;
            state.overlay_available = false;
            state.keyboard_available = false;
            state.text_input_available = false;
            state.overlay_visible = false;
            state.overlay_source_id = 0;
            state.session_generation = state.session_generation.wrapping_add(1);
            state.pending_overlay_reliable = None;
            state.pending_overlay_realtime = None;
            state.pending_motion = None;
            state.pending_buttons.clear();
            state.pending_scroll = [0.0; 2];
            state.pending_keys.clear();
            state.remote_text_input = None;
            state.pending_text_input_events.clear();
            state.pending_gamepad_realtime = None;
            state.pending_gamepad_reliable = None;
            state.gamepad_available = false;
            state.sent_layout = None;
            state.pending_layout = None;
            state.pending_workspace = None;
        }
        self.change(|view| {
            view.available = available;
            view.overlay_available = false;
            view.keyboard_available = false;
            view.gamepad_available = false;
            view.workspaces_available = false;
            view.workspaces.clear();
            view.monitors.clear();
            view.showing = None;
            view.active_source = None;
        });
    }

    /// Marks whether the current session negotiated `DESKTOP_OVERLAY_V1`.
    pub(crate) fn set_overlay_available(&self, available: bool) {
        {
            let mut state = self.lock();
            state.overlay_available = available;
            if !available {
                state.overlay_visible = false;
                state.pending_overlay_reliable = None;
                state.pending_overlay_realtime = None;
            }
        }
        self.change(|view| view.overlay_available = available);
    }

    /// True when the connected PC supports the in-VR desktop overlay.
    pub(crate) fn overlay_available(&self) -> bool {
        self.lock().overlay_available
    }

    /// Monotonic counter incremented on every session boundary so the menu
    /// detects fast reconnects between OpenXR frames.
    pub(crate) fn session_generation(&self) -> u64 {
        self.lock().session_generation
    }

    /// Publishes an in-VR desktop overlay update. `reliable` is true for
    /// open/close transitions (sent over TCP) and false for live pose drags
    /// (sent over UDP).
    pub(crate) fn publish_overlay(&self, update: DesktopOverlayUpdate, reliable: bool) {
        let mut state = self.lock();
        if !state.overlay_available {
            return;
        }
        state.overlay_visible = update.visible;
        state.overlay_source_id = update.source_id;
        if reliable {
            state.pending_overlay_reliable = Some(update);
            state.pending_overlay_realtime = None;
        } else {
            state.pending_overlay_realtime = Some(update);
        }
    }

    pub(crate) fn take_overlay_reliable(&self) -> Option<DesktopOverlayUpdate> {
        self.lock().pending_overlay_reliable.take()
    }

    pub(crate) fn take_overlay_realtime(&self) -> Option<DesktopOverlayUpdate> {
        self.lock().pending_overlay_realtime.take()
    }

    /// Marks whether the current session negotiated `POINTER_V1`.
    pub(crate) fn set_pointer_available(&self, available: bool) {
        let mut state = self.lock();
        state.pointer_available = available;
        if !available {
            state.pending_motion = None;
            state.pending_buttons.clear();
            state.pending_scroll = [0.0; 2];
        }
    }

    pub(crate) fn push_pointer_motion(&self, u: f32, v: f32) {
        if !u.is_finite() || !v.is_finite() {
            return;
        }
        let mut state = self.lock();
        if !state.pointer_available {
            return;
        }
        let source_id = state.view.showing.or_else(|| {
            state.overlay_visible.then(|| {
                if state.overlay_source_id != 0 {
                    state.overlay_source_id
                } else if let Some(active) = state.view.active_source {
                    active
                } else {
                    state
                        .view
                        .monitors
                        .first()
                        .map_or(1, |monitor| monitor.id.max(1))
                }
            })
        });
        let Some(source_id) = source_id else {
            return;
        };
        state.pending_motion = Some((source_id, u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)));
    }

    pub(crate) fn push_pointer_button(&self, button: PointerButtonId, pressed: bool) {
        let mut state = self.lock();
        if !state.pointer_available {
            return;
        }
        if state.pending_buttons.len() >= MAX_PENDING_POINTER_BUTTONS {
            state.pending_buttons.pop_front();
        }
        state.pending_buttons.push_back((button, pressed));
    }

    pub(crate) fn push_pointer_scroll(&self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let mut state = self.lock();
        if !state.pointer_available || (state.view.showing.is_none() && !state.overlay_visible) {
            return;
        }
        state.pending_scroll[0] += dx;
        state.pending_scroll[1] += dy;
    }

    pub(crate) fn take_pointer_motion(&self) -> Option<(u32, f32, f32)> {
        self.lock().pending_motion.take()
    }

    pub(crate) fn take_pointer_button(&self) -> Option<(PointerButtonId, bool)> {
        self.lock().pending_buttons.pop_front()
    }

    pub(crate) fn take_pointer_scroll(&self) -> Option<(f32, f32)> {
        let mut state = self.lock();
        let [dx, dy] = state.pending_scroll;
        if dx.abs() < 1e-4 && dy.abs() < 1e-4 {
            return None;
        }
        state.pending_scroll = [0.0; 2];
        Some((dx, dy))
    }

    /// Marks whether the current session negotiated `KEYBOARD_V1`.
    pub(crate) fn set_keyboard_available(&self, available: bool) {
        {
            let mut state = self.lock();
            state.keyboard_available = available;
            if !available {
                state.pending_keys.clear();
            }
        }
        self.change(|view| view.keyboard_available = available);
    }

    /// True when the connected PC supports `KEYBOARD_V1`.
    pub(crate) fn keyboard_available(&self) -> bool {
        self.lock().keyboard_available
    }

    /// Marks whether the current session negotiated `TEXT_INPUT_V1`.
    pub(crate) fn set_text_input_available(&self, available: bool) {
        let mut state = self.lock();
        state.text_input_available = available;
        if !available {
            state.remote_text_input = None;
            state.pending_text_input_events.clear();
        }
    }

    /// True when the connected PC supports bidirectional in-VR text input (`TEXT_INPUT_V1`).
    pub(crate) fn text_input_available(&self) -> bool {
        self.lock().text_input_available
    }

    /// Records the latest host text-field focus update for the overlay thread.
    pub(crate) fn set_remote_text_input(&self, update: RemoteTextInputState) {
        let mut state = self.lock();
        if state.text_input_available {
            state.remote_text_input = Some(update);
        }
    }

    /// Takes the newest unread host text-field focus update, if any.
    pub(crate) fn take_remote_text_input(&self) -> Option<RemoteTextInputState> {
        self.lock().remote_text_input.take()
    }

    /// Queues an in-VR text edit event for reliable delivery over TCP.
    pub(crate) fn push_text_input_event(
        &self,
        session_id: u32,
        action: TextInputAction,
        text: String,
    ) {
        let mut state = self.lock();
        if !state.text_input_available {
            return;
        }
        if state.pending_text_input_events.len() >= MAX_PENDING_TEXT_INPUT_EVENTS {
            state.pending_text_input_events.pop_front();
        }
        state
            .pending_text_input_events
            .push_back(OutgoingTextInputEvent {
                session_id,
                action,
                text,
            });
    }

    /// Takes the next queued in-VR text edit event, if any.
    pub(crate) fn take_text_input_event(&self) -> Option<OutgoingTextInputEvent> {
        self.lock().pending_text_input_events.pop_front()
    }

    /// Marks whether the current session negotiated `GAMEPAD_V1`.
    pub(crate) fn set_gamepad_available(&self, available: bool) {
        {
            let mut state = self.lock();
            state.gamepad_available = available;
            if !available {
                state.pending_gamepad_realtime = None;
                state.pending_gamepad_reliable = None;
            }
        }
        self.change(|view| view.gamepad_available = available);
    }

    /// True when the connected PC supports `GAMEPAD_V1`.
    pub(crate) fn gamepad_available(&self) -> bool {
        self.lock().gamepad_available
    }

    /// Queues a real-time gamepad update (latest wins over UDP).
    pub(crate) fn push_gamepad_realtime(&self, gp: snail_protocol::GamepadState) {
        let mut state = self.lock();
        if !state.gamepad_available {
            return;
        }
        state.pending_gamepad_realtime = Some(gp);
    }

    /// Queues a reliable gamepad update (TCP, used for neutral release on exit).
    pub(crate) fn push_gamepad_reliable(&self, gp: snail_protocol::GamepadState) {
        let mut state = self.lock();
        if !state.gamepad_available {
            return;
        }
        state.pending_gamepad_realtime = None;
        state.pending_gamepad_reliable = Some(gp);
    }

    pub(crate) fn take_gamepad_realtime(&self) -> Option<snail_protocol::GamepadState> {
        self.lock().pending_gamepad_realtime.take()
    }

    pub(crate) fn take_gamepad_reliable(&self) -> Option<snail_protocol::GamepadState> {
        self.lock().pending_gamepad_reliable.take()
    }

    /// Queues a Linux evdev key press or release for reliable delivery on TCP.
    pub(crate) fn push_key_event(&self, key: u16, pressed: bool) {
        let mut state = self.lock();
        if !state.keyboard_available {
            return;
        }
        if state.pending_keys.len() >= MAX_PENDING_KEY_EVENTS {
            state.pending_keys.pop_front();
        }
        state.pending_keys.push_back((key, pressed));
    }

    /// Asks the PC to use `layout` for the virtual keyboard. Queued once per
    /// session, and again when the layout changes.
    pub(crate) fn select_keyboard_layout(&self, layout: snail_protocol::HostKeyboardLayout) {
        let code = layout.select_code();
        let mut state = self.lock();
        if !state.keyboard_available || state.sent_layout == Some(code) {
            return;
        }
        state.sent_layout = Some(code);
        state.pending_layout = Some(code);
    }

    /// Takes the pending layout-select key code, if any.
    pub(crate) fn take_layout_select(&self) -> Option<u16> {
        self.lock().pending_layout.take()
    }

    /// Makes the next [`Self::select_keyboard_layout`] send again, in case the
    /// PC desktop reloaded its configuration meanwhile.
    pub(crate) fn forget_keyboard_layout(&self) {
        self.lock().sent_layout = None;
    }

    /// Marks whether the current session negotiated `WORKSPACES_V1` (with
    /// `KEYBOARD_V1`, which carries the switch).
    pub(crate) fn set_workspaces_available(&self, available: bool) {
        if !available {
            self.lock().pending_workspace = None;
        }
        self.change(|view| {
            view.workspaces_available = available;
            if !available {
                view.workspaces.clear();
            }
        });
    }

    /// The PC's latest `WorkspaceList`.
    pub(crate) fn set_workspaces(&self, workspaces: Vec<DesktopWorkspace>) {
        self.change(|view| {
            if view.workspaces_available {
                view.workspaces = workspaces;
            }
        });
    }

    /// Asks the PC to show workspace `id`. The list marks it focused right
    /// away so the dock answers before the PC confirms; false when `id` is
    /// not listed.
    pub(crate) fn select_workspace(&self, id: u16) -> bool {
        let Some(code) = snail_protocol::workspace_select_code(id) else {
            return false;
        };
        let listed = {
            let state = self.lock();
            state.view.workspaces_available && state.view.workspaces.iter().any(|w| w.id == id)
        };
        if !listed {
            return false;
        }
        self.lock().pending_workspace = Some(code);
        self.change(|view| {
            // Shown on another monitor: Hyprland moves focus there and the
            // old workspace stays on its own monitor. Otherwise it replaces
            // the old one on the focused monitor.
            let target_was_visible = view.workspaces.iter().any(|w| w.id == id && w.visible);
            for workspace in &mut view.workspaces {
                if workspace.id == id {
                    workspace.focused = true;
                    workspace.visible = true;
                } else if workspace.focused {
                    workspace.focused = false;
                    workspace.visible = target_was_visible;
                }
            }
        });
        true
    }

    /// Takes the pending workspace-select key code, if any.
    pub(crate) fn take_workspace_select(&self) -> Option<u16> {
        self.lock().pending_workspace.take()
    }

    /// Takes the next queued key event, if any.
    pub(crate) fn take_key_event(&self) -> Option<(u16, bool)> {
        self.lock().pending_keys.pop_front()
    }

    pub(crate) fn end_session(&self) {
        self.begin_session(false);
    }

    pub(crate) fn set_monitors(&self, monitors: Vec<DesktopMonitor>) {
        self.change(|view| view.monitors = monitors);
    }

    /// The stream now shows desktop `source_id`, or immersive content.
    pub(crate) fn set_showing(&self, source_id: Option<u32>) {
        self.change(|view| {
            view.showing = source_id;
            if let Some(id) = source_id {
                view.active_source = Some(id);
            }
        });
    }

    /// Records the active monitor reported by the desktop layer stream.
    pub(crate) fn set_active_source(&self, source_id: Option<u32>) {
        self.change(|view| {
            if let Some(id) = source_id {
                view.active_source = Some(id);
            }
        });
    }

    pub(crate) fn view(&self) -> DesktopView {
        self.lock().view.clone()
    }

    /// The user picked `source_id`; false when it is not listed.
    pub(crate) fn select(&self, source_id: u32) -> bool {
        let listed = {
            let mut state = self.lock();
            let listed = state.view.available
                && state
                    .view
                    .monitors
                    .iter()
                    .any(|monitor| monitor.id == source_id);
            if listed {
                state.select = Some(source_id);
                if state.overlay_visible {
                    state.overlay_source_id = source_id;
                }
            }
            listed
        };
        if listed {
            self.change(|view| view.active_source = Some(source_id));
        }
        listed
    }

    /// The selection the worker has to send, once.
    pub(crate) fn take_selection(&self) -> Option<u32> {
        self.lock().select.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: u32, name: &str) -> DesktopMonitor {
        DesktopMonitor {
            id,
            kind: SourceKind::Monitor,
            name: name.into(),
            width: 1_920,
            height: 1_080,
            refresh_millihz: 60_000,
        }
    }

    fn workspace(id: u16, visible: bool, focused: bool) -> DesktopWorkspace {
        DesktopWorkspace {
            id,
            windows: 1,
            visible,
            focused,
        }
    }

    fn focus_marks(desktop: &DesktopHandle) -> Vec<(u16, bool, bool)> {
        desktop
            .view()
            .workspaces
            .iter()
            .map(|w| (w.id, w.visible, w.focused))
            .collect()
    }

    #[test]
    fn workspace_picks_need_the_capability_and_a_listed_workspace() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_workspaces(vec![workspace(1, true, true)]);
        assert!(desktop.view().workspaces.is_empty(), "not negotiated");
        assert!(!desktop.select_workspace(1));

        desktop.set_workspaces_available(true);
        desktop.set_workspaces(vec![workspace(1, true, true), workspace(3, false, false)]);
        assert!(!desktop.select_workspace(2), "not listed");
        assert!(desktop.select_workspace(3));
        assert!(desktop.select_workspace(1));
        // Only the last pick goes out.
        assert_eq!(
            desktop.take_workspace_select(),
            snail_protocol::workspace_select_code(1)
        );
        assert_eq!(desktop.take_workspace_select(), None);

        desktop.end_session();
        assert!(desktop.view().workspaces.is_empty());
        assert!(!desktop.view().workspaces_available);
    }

    #[test]
    fn a_pick_moves_the_focus_mark_before_the_pc_answers() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_workspaces_available(true);
        // 1 focused on monitor A, 2 shown on monitor B, 3 hidden.
        desktop.set_workspaces(vec![
            workspace(1, true, true),
            workspace(2, true, false),
            workspace(3, false, false),
        ]);
        assert!(desktop.select_workspace(3));
        assert_eq!(
            focus_marks(&desktop),
            [(1, false, false), (2, true, false), (3, true, true)]
        );
        // Picking the one on the other monitor keeps 3 shown on its own.
        assert!(desktop.select_workspace(2));
        assert_eq!(
            focus_marks(&desktop),
            [(1, false, false), (2, true, true), (3, true, false)]
        );
    }

    #[test]
    fn selections_need_a_desktop_session_and_a_listed_monitor() {
        let desktop = DesktopHandle::default();
        assert!(!desktop.select(1), "no session");
        desktop.begin_session(true);
        let start = desktop.view().revision;
        desktop.set_monitors(vec![monitor(1, "DP-1"), monitor(2, "HDMI-A-1")]);
        desktop.set_showing(Some(1));
        let view = desktop.view();
        assert!(view.available);
        assert_eq!(view.showing, Some(1));
        assert_ne!(view.revision, start);
        // Same list again: nothing changed.
        desktop.set_monitors(vec![monitor(1, "DP-1"), monitor(2, "HDMI-A-1")]);
        assert_eq!(desktop.view().revision, view.revision);
        assert!(!desktop.select(9));
        assert!(desktop.select(2));
        assert_eq!(desktop.take_selection(), Some(2));
        assert_eq!(desktop.take_selection(), None);
        // The session ends: the list and any pending pick are gone.
        assert!(desktop.select(1));
        desktop.end_session();
        assert_eq!(desktop.take_selection(), None);
        let view = desktop.view();
        assert!(!view.available && view.monitors.is_empty() && view.showing.is_none());
    }
}

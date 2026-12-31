//! The controller guide inside the overlay: when it comes up, what gives way
//! to it and what it leaves behind.

use snail_openxr_client::{OverlayFrameInput, OverlayFrameOutput};

use super::super::*;
use super::{Readiness, Tour, TourInput};
use crate::settings::ZenScene;

/// The first connection has to hold this long before the guide comes up.
const STEADY_S: f32 = 1.5;

/// The guide and what is known about showing it.
#[derive(Default)]
pub(crate) struct TourSlot {
    pub(super) running: Option<Box<Tour>>,
    /// Never offered on this headset yet.
    pending: bool,
    /// «Guía de mandos» was pressed in the menu.
    requested: bool,
    connected_for: f32,
    paused: bool,
}

impl TourSlot {
    pub(crate) fn new(pending: bool) -> Self {
        Self {
            pending,
            ..Self::default()
        }
    }

    pub(crate) fn request(&mut self) {
        self.requested = true;
    }

    /// It is up or about to be: others wait for their turn.
    pub(crate) fn comes_first(&self) -> bool {
        self.pending || self.requested || self.running.is_some()
    }

    #[cfg(test)]
    pub(super) fn running(&self) -> Option<&Tour> {
        self.running.as_deref()
    }
}

impl MenuOverlay {
    /// Layer of the guide's tag, after every other.
    pub(in super::super) fn tag_layer(&self) -> usize {
        STROKES
            + if self.arpa.is_some() {
                snail_ui::Stroke::ALL.len()
            } else {
                0
            }
    }

    pub(in super::super) fn tag_image(&mut self) -> Option<Arc<OverlayImage>> {
        self.tour.running.as_mut()?.tag_image()
    }

    /// The guide's frame. `true` when it has the headset: nothing else of the
    /// overlay runs and the PC gets both controllers at rest.
    pub(in super::super) fn frame_tour(
        &mut self,
        now_ns: u64,
        dt: f32,
        input: &OverlayFrameInput,
        output: &mut OverlayFrameOutput,
    ) -> bool {
        let asleep = Self::sleep_phase_active(self.sleep_phase);
        let pairing = self
            .pairing
            .as_ref()
            .is_some_and(|pairing| pairing.view().phase.needs_attention());
        let taken = self.alarm.ringing || pairing || asleep;
        self.start_tour_when_due(dt, taken, input, output);
        let Some(mut tour) = self.tour.running.take() else {
            return false;
        };
        // Until it is painted, all goes on as before under it.
        match tour.prepare(dt, self.reduce_motion) {
            Readiness::Painting => {
                self.tour.running = Some(tour);
                return false;
            }
            Readiness::Failed => {
                log::error!("SnailXR controller guide could not be painted");
                return false;
            }
            Readiness::Ready => {}
        }
        if taken || (self.open && !tour.has_menu_open()) {
            if !std::mem::replace(&mut self.tour.paused, true) {
                if asleep && tour.has_menu_open() {
                    self.close(output);
                }
                tour.pause();
                self.leave_the_room();
            }
            self.tour.running = Some(tour);
            return false;
        }
        if std::mem::take(&mut self.tour.paused) {
            self.enter_the_room(output);
        }
        output.forwarded_inputs = self.gate.forward(input.inputs, true);
        self.prev_grip_pressed =
            [LEFT, RIGHT].map(|hand| input.inputs[hand].is_some_and(|c| c.grip >= GRAB_PRESS));
        self.last_now_s = seconds(input);
        // Pressed for the guide, not for the menu.
        self.hold.reset();

        let zen_sky = self
            .renderer
            .zen_scenery()
            .filter(|scenery| scenery.scene == ZenScene::PaintedSky)
            .map(|scenery| scenery.sky.clone());
        let step = tour.step(&TourInput {
            now_ns,
            dt,
            focused: input.focused,
            head: input.head,
            aim: input.aim,
            inputs: input.inputs,
            bare_hands: input.optical_hands.iter().any(Option::is_some),
            generation: input.reference_space_generation,
            menu_hold: self.timing,
            calm: self.reduce_motion,
            language: self.ui_language,
            zen_ready: zen_sky.is_some(),
        });
        for (hand, amplitude, milliseconds) in step.haptics {
            let controller = if hand == LEFT {
                ControllerId::LEFT
            } else {
                ControllerId::RIGHT
            };
            self.emit_haptic(output, controller, amplitude, milliseconds);
        }
        match step.menu {
            Some(true) if !self.open => self.open(input, output),
            Some(false) => self.close(output),
            _ => {}
        }
        if step.keep_dock_dwell && !self.workspace_dock_dwell {
            self.workspace_dock_dwell = true;
            self.renderer.set_workspace_dock_dwell(true);
        }
        if step.keep_typing && !self.keyboard.dwell_enabled() {
            self.keyboard.set_dwell_enabled(true);
            self.persist_vr_desktop_prefs();
        }
        if step.wants_zen_sky && self.zen_state.scene != Some(ZenScene::PaintedSky) {
            self.renderer.set_zen_scene(Some(ZenScene::PaintedSky));
            self.zen_state.scene = Some(ZenScene::PaintedSky);
        }
        if step.finished {
            log::info!("SnailXR controller guide closed");
            self.close(output);
            self.leave_the_room();
            return true;
        }

        let ring_ready = self.sync_tour_pictures(&tour);
        if self.open {
            if let Some(pose) = tour.menu_pose() {
                self.panel_pose = pose;
            }
            self.panel_generation = Some(input.reference_space_generation);
            self.draw_menu_untouched(input, dt, output);
        }
        tour.draw(
            self.tag_layer(),
            ring_ready,
            input.opacity_available,
            zen_sky.as_ref(),
            input.head,
            output,
        );
        self.apply_brightness(dt, output);
        self.tour.running = Some(tour);
        true
    }

    fn start_tour_when_due(
        &mut self,
        dt: f32,
        taken: bool,
        input: &OverlayFrameInput,
        output: &mut OverlayFrameOutput,
    ) {
        let slot = &mut self.tour;
        if slot.running.is_some() || !(slot.pending || slot.requested) {
            slot.requested = false;
            return;
        }
        let here = input.focused && input.head.is_some() && !taken;
        slot.connected_for = if here && self.connected_host_name.is_some() {
            slot.connected_for + dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        if !here || !(slot.requested || slot.connected_for >= STEADY_S) {
            return;
        }
        // Coming up is enough to count as seen, however it ends.
        if std::mem::take(&mut slot.pending) {
            self.renderer.set_tour_seen();
        }
        slot.requested = false;
        // It takes the headset once it is painted.
        slot.paused = true;
        let layout = self.keyboard.keyboard_layout();
        match Tour::new(self.appearance, self.ui_language, layout) {
            Ok(tour) => {
                log::info!("SnailXR controller guide starts");
                self.close(output);
                self.tour.running = Some(Box::new(tour));
            }
            Err(error) => log::error!("SnailXR controller guide unavailable: {error}"),
        }
    }

    /// Lets go of the PC: no button, key or drag stays down there, and it sees
    /// the user as away, like in desktop mode.
    fn enter_the_room(&mut self, output: &mut OverlayFrameOutput) {
        self.release_desktop_pointer();
        self.release_keyboard();
        self.vr_desktop_grab = None;
        self.space_drag.release();
        if self.gamepad_mode {
            self.set_gamepad_mode(false, output);
        }
        self.aim_filter.reset();
        if let Some(video) = &self.video {
            video.set_desktop_mode(true);
        }
    }

    fn leave_the_room(&mut self) {
        if let Some(video) = &self.video {
            video.set_desktop_mode(self.desktop_mode);
        }
        self.hold.reset();
        self.menu_button.reset(true);
        self.pointer.arm_after_release();
        self.requested_ring = None;
    }

    /// Asks for the pictures the guide borrows from the real panels. `true`
    /// when the ring on hand is the one it shows.
    fn sync_tour_pictures(&mut self, tour: &Tour) -> bool {
        if let Some(visual) = tour.keyboard_visual() {
            if self.last_keyboard_visual.as_ref() != Some(&visual) {
                self.last_keyboard_visual = Some(visual.clone());
                self.renderer.request_keyboard(visual);
            }
        }
        if let Some(paint) = tour.dock_paint() {
            if self.dock_painted.as_ref() != Some(&paint) {
                self.renderer.set_workspace_dock(paint.clone());
                self.dock_painted = Some(paint);
            }
        }
        let bubble = tour.bubble();
        if self.zen_state.bubble != Some(bubble) {
            self.renderer.set_zen_bubble(bubble);
            self.zen_state.bubble = Some(bubble);
        }
        let Some(fill) = tour.ring() else {
            return false;
        };
        let step = ((fill.clamp(0.0, 1.0) * f32::from(RING_STEPS)) as u16).min(RING_STEPS);
        if self.requested_ring != Some(step) {
            self.renderer.request_ring(Some(step));
            self.requested_ring = Some(step);
        }
        self.renderer
            .ring_image()
            .is_some_and(|(painted, _)| painted.abs_diff(step) <= 2)
    }

    /// The real menu, to be seen and not touched.
    fn draw_menu_untouched(
        &mut self,
        input: &OverlayFrameInput,
        dt: f32,
        output: &mut OverlayFrameOutput,
    ) {
        let mut away = *input;
        away.aim = [None; 2];
        away.inputs = [None; 2];
        if self.arpa.is_some() {
            self.frame_arpa(&away, dt, output);
        } else if input.goo_available {
            self.frame_rocio(&away, dt, output);
        } else {
            output
                .quads
                .push(OverlayQuad::new(PANEL, self.panel_pose, PANEL_SIZE));
        }
    }
}

//! `OverlayClient` implementation and cursor/beam image helpers for [`MenuOverlay`].

use super::*;

impl OverlayClient for MenuOverlay {
    fn pc_content(&mut self, content: snail_openxr_client::PcContent) {
        self.zen_backdrop.set_content(content);
    }

    fn passthrough_available(&mut self, full: bool, window: bool) {
        self.room_available = full;
        self.room_windows = window;
        self.zen.set_room_available(full);
    }

    fn room_tones_available(&mut self, available: bool) {
        self.room_depth = available;
        self.renderer.set_room_depth(available);
    }

    fn resting(&self) -> bool {
        self.sleep_dim.target.is_some()
    }

    fn hands_resting(&self) -> bool {
        self.sleep_hands.resting()
    }

    fn on_headset_optics(&mut self, optics: snail_core::HeadsetOptics) {
        if let Some(video) = &self.video {
            video.set_headset_optics(optics);
        }
    }

    fn hand_tracking_enabled(&self) -> bool {
        self.video
            .as_ref()
            .is_none_or(crate::network::VideoHandoff::hand_tracking_enabled)
    }

    fn hand_tracking_streaming(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(crate::network::VideoHandoff::hand_tracking_streaming)
    }

    fn on_hand_tracking(&mut self, snapshot: snail_core::HandTrackingSnapshot) {
        if let Some(video) = &self.video {
            video.try_publish_hands(snapshot);
        }
    }

    fn meta_body_request(&self) -> snail_core::MetaBodyRequest {
        self.video.as_ref().map_or_else(Default::default, |video| {
            let link = video.meta_body();
            // PICO has no permission for it: asking would wait forever.
            let granted =
                crate::meta_body::on_pico() || crate::meta_body::permission::granted(link.wanted());
            link.request(granted)
        })
    }

    fn on_meta_body(&mut self, snapshot: snail_core::MetaBodySnapshot) {
        if let Some(probe) = &mut self.body_probe {
            probe.joints(&snapshot);
        }
        if let Some(video) = &self.video {
            video.meta_body().publish(snapshot);
        }
    }

    fn on_meta_body_skeleton(&mut self, skeleton: snail_core::MetaBodySkeletonSnapshot) {
        if let Some(probe) = &mut self.body_probe {
            probe.skeleton(&skeleton);
        }
        if let Some(video) = &self.video {
            video.meta_body().publish_skeleton(skeleton);
        }
    }

    fn on_user_presence(&mut self, present: bool) {
        if let Some(video) = &self.video {
            video.set_user_present(present);
        }
    }

    fn layer_specs(&self) -> Vec<OverlayLayerSpec> {
        let spec = |width, height| OverlayLayerSpec { width, height };
        let kind = if self.arpa.is_some() {
            crate::settings::MenuKind::Arpa
        } else {
            crate::settings::MenuKind::Rocio
        };
        let (panel_width, panel_height) = render::panel_size(kind);
        let mut specs = vec![
            spec(panel_width, panel_height),
            spec(BEAM_PIXELS[0], BEAM_PIXELS[1]),
            spec(CURSOR_PIXELS, CURSOR_PIXELS),
            spec(RING_SIZE, RING_SIZE),
            spec(keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT),
            spec(
                keyboard::KEYBOARD_BUBBLE_WIDTH,
                keyboard::KEYBOARD_BUBBLE_HEIGHT,
            ),
            spec(BEAM_PIXELS[0], BEAM_PIXELS[1]),
            spec(CURSOR_PIXELS, CURSOR_PIXELS),
            spec(
                desktop_toolbar::TOOLBAR_WIDTH,
                desktop_toolbar::TOOLBAR_HEIGHT,
            ),
            spec(toast::TOAST_WIDTH, toast::TOAST_HEIGHT),
            spec(zen_art::BUBBLE_PX, zen_art::BUBBLE_PX),
            spec(workspace_dock::DOCK_WIDTH, workspace_dock::DOCK_HEIGHT),
            spec(game_launcher::PANEL_WIDTH, game_launcher::PANEL_HEIGHT),
        ];
        if self.arpa.is_some() {
            debug_assert_eq!(specs.len(), STROKES);
            specs.extend(snail_ui::Stroke::ALL.map(|stroke| {
                let (width, height) = stroke.size();
                spec(width, height)
            }));
        }
        debug_assert_eq!(specs.len(), self.tag_layer());
        specs.push(spec(tour::TAG_PX[0], tour::TAG_PX[1]));
        specs
    }

    fn goo_layer_specs(&self) -> Vec<GooLayerSpec> {
        let (width, height) = rocio::GOO_SIZE_PX;
        let (atlas_width, atlas_height) = rocio::ATLAS_SIZE;
        let (watch_width, watch_height) = watch::WATCH_SIZE_PX;
        let (watch_atlas_width, watch_atlas_height) = watch_face::ATLAS_SIZE;
        let mut specs = vec![
            GooLayerSpec {
                width,
                height,
                atlas_width,
                atlas_height,
            },
            GooLayerSpec {
                width: watch_width,
                height: watch_height,
                atlas_width: watch_atlas_width,
                atlas_height: watch_atlas_height,
            },
        ];
        let (streamers_width, streamers_height) = side::LAYER_SIZE_PX;
        specs.push(GooLayerSpec {
            width: streamers_width,
            height: streamers_height,
            atlas_width: side_face::ATLAS_SIZE.0,
            atlas_height: side_face::ATLAS_SIZE.1,
        });
        if self.goo_demo.is_some() {
            specs.push(goo_demo::GooDemo::spec());
        } else {
            specs.push(GooLayerSpec {
                width: desktop_toolbar::TOOLBAR_WIDTH,
                height: desktop_toolbar::TOOLBAR_HEIGHT,
                atlas_width: desktop_toolbar::TOOLBAR_ATLAS_SIZE.0,
                atlas_height: desktop_toolbar::TOOLBAR_ATLAS_SIZE.1,
            });
        }
        specs
    }

    fn latest_goo_atlas(
        &mut self,
        layer: usize,
        uploaded_revision: u64,
    ) -> Option<Arc<OverlayImage>> {
        match layer {
            GOO_MENU => self
                .atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_WATCH => self
                .watch_atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_SIDE => self
                .streamers
                .atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_TOOLBAR => {
                if let Some(demo) = self.goo_demo.as_mut() {
                    demo.latest_atlas(uploaded_revision)
                } else {
                    self.toolbar_atlas
                        .as_ref()
                        .map(|atlas| atlas.image.clone())
                        .filter(|image| image.revision > uploaded_revision)
                }
            }
            _ => None,
        }
    }

    fn frame(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        let now = input.display_time.as_nanos();
        let dt = self
            .last_time_ns
            .map_or(0.0, |last| now.saturating_sub(last) as f32 * 1e-9);
        self.last_time_ns = Some(now);
        let in_use = self.open || self.watch.is_expanded();
        self.sleep_hands
            .step(now, self.sleep_phase, in_use, permission::volume_pressed);
        // Bare left hand, palm to the face, thumb and index: the monitor.
        let pinch = self.monitor_pinch.update(
            now,
            input.optical_hands[LEFT].as_ref().filter(|_| input.focused),
            input.head,
        );
        output.pinch_claimed[LEFT] = pinch.claimed;
        let mut unclaimed = *input;
        if pinch.claimed {
            unclaimed.inputs[LEFT] = Some(snail_core::ControllerInputSnapshot::ZERO);
        }
        let input = &unclaimed;
        let use_goo_toolbar = input.goo_available && self.goo_demo.is_none();
        if let Some(demo) = &mut self.goo_demo {
            demo.frame(input, GOO_DEMO, output);
        } else if use_goo_toolbar {
            let seen_tb = self
                .toolbar_atlas
                .as_ref()
                .map_or(0, |atlas| atlas.image.revision);
            if let Some(atlas) = self.renderer.toolbar_atlas_since(seen_tb) {
                self.toolbar_atlas = Some(atlas);
                self.toolbar_uniforms = None;
            }
        }
        if self.arpa.is_none() && self.rocio_layout != Some(input.goo_available) {
            self.rocio_layout = Some(input.goo_available);
            self.renderer.set_rocio(input.goo_available);
            log::info!(
                "SnailXR menu layout: {}",
                if input.goo_available {
                    "Rocío"
                } else {
                    "panel (no «Gota» layer)"
                }
            );
        }

        let grip_pressed = [LEFT, RIGHT]
            .map(|hand| input.focused && input.inputs[hand].is_some_and(|c| c.grip >= GRAB_PRESS));

        let mut toggle_vr_desktop_requested = pinch.fired;
        let mut toggle_keyboard_requested = false;
        while let Some(event) = self.renderer.try_event() {
            match event {
                MenuEvent::Close => self.close(output),
                MenuEvent::HoldChanged(hold) => {
                    self.timing = HoldTiming::with_threshold(hold.nanos());
                }
                MenuEvent::RefreshRate(hz) => output.request_refresh_hz = Some(hz),
                MenuEvent::DesktopLayout(layout) => self.desktop_layout = layout,
                MenuEvent::Compositor(settings) => self.compositor = compositor_prefs(settings),
                MenuEvent::DesktopRecenter => {
                    output.desktop_recenter = true;
                    if self.open {
                        self.place_panel(input);
                    }
                    if self.vr_desktop_open {
                        self.recenter_vr_desktop(input);
                    }
                }
                MenuEvent::ToggleVrDesktop => toggle_vr_desktop_requested = true,
                MenuEvent::ToggleKeyboard => toggle_keyboard_requested = true,
                MenuEvent::Appearance(appearance) => {
                    self.appearance = appearance;
                    if let Some(arpa) = &self.arpa {
                        arpa.strokes.show(appearance);
                    }
                    self.requested_ring = None;
                    self.last_toolbar_state = None;
                    self.last_toolbar_atlas_state = None;
                    self.toolbar_uniforms = None;
                    if let Some(face) = &self.watch_face {
                        face.set_style(appearance, self.watch.config().clock);
                    }
                }
                MenuEvent::Watch(settings) => self.set_watch(settings),
                MenuEvent::ReduceMotion(on) => {
                    self.reduce_motion = on;
                    if on {
                        self.watch_inbox_swipe_spring = None;
                    }
                    self.menu_theme.set_reduce_motion(on);
                    self.watch_theme.set_reduce_motion(on);
                    if let Some(arpa) = &mut self.arpa {
                        arpa.stage.set_reduce_motion(on);
                    }
                    self.rocio.set_reduce_motion(on);
                    self.watch.set_reduce_motion(on);
                    self.watch_uniforms = None;
                    self.streamers.bubble.set_reduce_motion(on);
                    self.streamers.uniforms = None;
                    self.keyboard_presence.set_reduce_motion(on);
                    self.toolbar_presence.set_reduce_motion(on);
                    self.dock.set_reduce_motion(on);
                    self.toolbar_uniforms = None;
                    self.goo_uniforms = None;
                }
                MenuEvent::Haptics(on) => {
                    self.menu_haptics = on;
                }
                MenuEvent::WorkspaceDock(on) => {
                    self.workspace_dock_enabled = on;
                }
                MenuEvent::GamesOnConnect(on) => {
                    self.launcher.set_enabled(on);
                }
                MenuEvent::WorkspaceDockDwell(on) => {
                    self.workspace_dock_dwell = on;
                }
                MenuEvent::GamepadMode(on) => {
                    self.set_gamepad_mode(on, output);
                }
                MenuEvent::KeyboardDwell(on, ms) => {
                    self.keyboard.set_dwell_delay_ms(ms);
                    self.keyboard.set_dwell_enabled(on);
                }
                MenuEvent::Brightness(brightness) => self.brightness = brightness,
                MenuEvent::Passthrough(passthrough) => self.passthrough = passthrough,
                MenuEvent::SleepBrightness(percent) => {
                    self.sleep_dim.target = percent.map(f32::from);
                }
                MenuEvent::AlarmRinging(ringing) => self.alarm_rings(ringing, output),
                MenuEvent::SleepPhase(phase) => {
                    self.sleep_phase = phase;
                    let active = Self::sleep_phase_active(phase);
                    if self.sleep_optimistic.is_some_and(|(opt, _)| opt == active) {
                        self.sleep_optimistic = None;
                    }
                }
                MenuEvent::HostName(name) => self.connected_host_name = name,
                MenuEvent::Touch(touch) => {
                    if self.open {
                        let (amplitude, milliseconds) = touch.pulse();
                        // The stick that changes the color is the left one.
                        let hand = if self.pointer.hand() == LEFT {
                            ControllerId::LEFT
                        } else {
                            ControllerId::RIGHT
                        };
                        self.emit_haptic(output, hand, amplitude, milliseconds);
                    }
                }
                MenuEvent::ArpaRow(row) => {
                    if let Some(arpa) = &mut self.arpa {
                        arpa.stage.set_row(row, seconds(input));
                    }
                }
                MenuEvent::SpaceDrag(on) => self.streamers.space_drag = on,
                MenuEvent::ZenMode(on) => {
                    self.zen_enabled = on;
                    if !on {
                        self.zen.leave();
                        if self.desktop_mode {
                            self.set_desktop_mode(false, input, output);
                        }
                    }
                }
                MenuEvent::BodySource(source) => self.streamers.tracking.picked_source(source),
                MenuEvent::ControllerTour => self.tour.request(),
                MenuEvent::Language(language) => {
                    self.ui_language = language;
                    self.streamers.language = language;
                    self.keyboard.set_ui_language(language);
                    self.last_toolbar_state = None;
                    self.last_toolbar_atlas_state = None;
                    self.toolbar_uniforms = None;
                }
                MenuEvent::GlassBlur(on) => {
                    self.glass_blur_setting = on;
                    if !on {
                        self.last_blur_gpu_us = 0;
                        self.renderer.set_glass_blur_gpu_us(0);
                    }
                }
            }
        }
        let blur_now_s = seconds(input);
        self.sync_glass_look(input.glass_blur_source, blur_now_s);
        let blur_us = if self.glass_blur {
            input.glass_blur_gpu_us
        } else {
            0
        };
        if (blur_us == 0) != (self.last_blur_gpu_us == 0)
            || (self.glass_blur
                && blur_now_s - self.last_blur_gpu_sent_s >= 0.25
                && blur_us != self.last_blur_gpu_us)
        {
            self.last_blur_gpu_us = blur_us;
            self.last_blur_gpu_sent_s = blur_now_s;
            self.renderer.set_glass_blur_gpu_us(blur_us);
        }
        output.desktop_layout = self.desktop_layout;
        output.compositor = self.compositor;
        self.follow_refresh(input.display_refresh, output);

        let right = input.inputs[RIGHT].filter(|_| input.focused);
        let gesture = match right {
            Some(right) => {
                let stick =
                    right.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK as u16 != 0;
                self.hold.update(now, stick, self.timing)
            }
            None => {
                self.hold.reset();
                hold::HoldUpdate::default()
            }
        };
        let b_held = right.is_some_and(|right| right.buttons_pressed & BUTTON_B != 0);
        let b_pressed = b_held && !self.b_was_held;
        self.b_was_held = b_held;
        let mut stick_tap = false;
        if self.open_at_start && input.focused && input.head.is_some() {
            self.open_at_start = false;
            if !self.open {
                self.open(input, output);
            }
        }
        self.follow_pairing(input, output);
        self.follow_alarm(input, output);
        if self.frame_tour(now, dt, input, output) {
            return;
        }
        if self.alarm.ringing && (gesture.fired || gesture.short_press || b_pressed) {
            // The stick or B turns the alarm off, which closes what the alarm
            // opened.
            self.renderer.command(arpa::Commands {
                dismiss: true,
                ..arpa::Commands::default()
            });
        } else if gesture.fired {
            if self.open {
                self.close(output);
            } else {
                self.open(input, output);
            }
        } else if gesture.short_press {
            if self.open {
                self.close(output);
            } else {
                stick_tap = true;
            }
        }

        // The watch takes the laser first; while it is claimed (or Monitor was
        // just pressed), suppress both hands for menu/desktop pointing so the
        // watch-wearing hand does not shoot a second laser into the menu or
        // newly opened desktop.
        let now_s = seconds(input);
        self.last_now_s = now_s;
        let dt_clamped = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let raw = input;
        let watch = self.frame_watch(raw, dt_clamped, output);
        if watch.clip {
            self.save_clip_from_watch(now_s);
        }
        if watch.mic_toggle {
            self.toggle_mic_from_watch(now_s);
        }
        if watch.keyboard {
            toggle_keyboard_requested = true;
        }
        if watch.menu {
            if self.open {
                self.close(output);
            } else {
                self.open(raw, output);
            }
        }
        if let Some(pct) = watch.brightness_set {
            let next = crate::settings::Brightness::from_percent(f32::from(pct))
                .unwrap_or(self.brightness);
            if next != self.brightness {
                self.brightness = next;
                self.renderer.set_brightness(next, watch.brightness_commit);
            } else if watch.brightness_commit {
                self.renderer.set_brightness(self.brightness, true);
            }
        } else if watch.brightness_commit {
            self.renderer.set_brightness(self.brightness, true);
        }
        if let Some(pct) = watch.room_mix_set {
            if pct == 0 {
                self.room_mix.set_on(false);
            } else {
                use crate::settings::{PassthroughSettings, RoomMode};
                self.room_mix.set_on(true);
                let changed = if self.passthrough.mode == RoomMode::Wireframe {
                    let snapped =
                        (((f32::from(pct) / f32::from(PassthroughSettings::WIREFRAME_STEP)).round()
                            * f32::from(PassthroughSettings::WIREFRAME_STEP))
                            as u8)
                            .clamp(
                                PassthroughSettings::MIN_WIREFRAME_EDGE,
                                PassthroughSettings::MAX_WIREFRAME_EDGE,
                            );
                    if self.passthrough.wireframe_edge_percent != snapped {
                        self.passthrough.wireframe_edge_percent = snapped;
                        true
                    } else {
                        false
                    }
                } else {
                    let snapped = (((f32::from(pct) / f32::from(PassthroughSettings::MIX_STEP))
                        .round()
                        * f32::from(PassthroughSettings::MIX_STEP))
                        as u8)
                        .clamp(PassthroughSettings::MIN_MIX, PassthroughSettings::MAX_MIX);
                    if self.passthrough.mode != RoomMode::Mix
                        || self.passthrough.mix_percent != snapped
                    {
                        self.passthrough.mode = RoomMode::Mix;
                        self.passthrough.mix_percent = snapped;
                        true
                    } else {
                        false
                    }
                };
                if changed || watch.room_mix_commit {
                    self.renderer
                        .set_passthrough(self.passthrough, watch.room_mix_commit);
                }
            }
        } else if watch.room_mix_commit {
            self.renderer.set_passthrough(self.passthrough, true);
        }
        if let Some(ex) = &self.overlay_ex {
            if self.toast_ctrl.update(ex, now_s).is_some() {
                self.toast_pose = None;
                self.toast_generation = None;
                if let Some(item) = self.toast_ctrl.active() {
                    self.toast_waiting_image = true;
                    self.renderer.request_toast(item.clone());
                }
            }
        }
        if self.toast_waiting_image {
            if let Some(img) = self.renderer.toast_image() {
                if img.revision != self.last_toast_rev {
                    self.last_toast_rev = img.revision;
                    self.toast_waiting_image = false;
                    self.toast_ctrl.on_image_arrived(now_s);
                }
            }
        }
        let overlay_supported = self
            .desktop
            .as_ref()
            .is_none_or(|desktop| desktop.overlay_available());
        if watch.monitor {
            self.press_monitor(raw, overlay_supported, output);
        }
        if self.open && self.panel_generation != Some(raw.reference_space_generation) {
            self.place_panel(raw);
        }
        let streamers =
            self.frame_streamers(raw, watch.claimed.is_none() && !watch.monitor, output);
        let pointing = (watch.claimed.is_some() || watch.monitor || streamers.claimed.is_some())
            .then(|| {
                let mut pointing = *raw;
                pointing.aim = [None; 2];
                pointing.inputs = [None; 2];
                pointing
            });
        let input = pointing.as_ref().unwrap_or(raw);

        // Close the in-VR desktop overlay automatically if the session ended,
        // reconnected between frames, or switched into standalone desktop mode.
        let current_session_gen = self
            .desktop
            .as_ref()
            .map(|desktop| desktop.session_generation());
        let session_changed = self.vr_desktop_session_gen.is_some()
            && self.vr_desktop_session_gen != current_session_gen;
        if self.vr_desktop_open
            && (!overlay_supported || input.desktop_shape.is_some() || session_changed)
        {
            self.vr_desktop_open = false;
            self.vr_desktop_grab = None;
            self.vr_desktop_session_gen = None;
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.release_desktop_pointer();
            self.release_keyboard();
            self.aim_filter.reset();
            if !session_changed {
                self.publish_vr_desktop(true);
            } else {
                self.last_published_vr_overlay = None;
            }
        }

        // Desktop mode lasts as long as the screen: closing it (toolbar, Menu
        // button, watch, a new session) leaves the mode too.
        if self.desktop_mode && !self.vr_desktop_open {
            self.set_desktop_mode(false, input, output);
        }

        let is_standalone_desktop = input.desktop_shape.is_some();
        if self.was_standalone_desktop && !is_standalone_desktop {
            // Transitioning from the initial standalone desktop screen into VR
            // (e.g. VRChat): ensure the keyboard is visible together with the
            // in-VR desktop screen even if it was hidden earlier.
            self.keyboard_presence.show_immediate();
        }
        self.was_standalone_desktop = is_standalone_desktop;

        if let Some(on) = self.streamers.space_drag_changed.take() {
            self.renderer.set_space_drag(on);
        }
        let drag_on = self.streamers.space_drag && self.streamers.space_drag_session;
        let menu_owned = overlay_supported || drag_on;
        let gamepad_available = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.gamepad_available());
        let desktop_showing = self.vr_desktop_open || input.desktop_shape.is_some();
        if self.gamepad_mode && (!gamepad_available || !desktop_showing) {
            self.set_gamepad_mode(false, output);
        }
        let left_l3 = raw.inputs[LEFT].is_some_and(|left| {
            u64::from(left.buttons_pressed) & touch_plus_buttons::THUMBSTICK_CLICK != 0
        });
        let right_r3 = raw.inputs[RIGHT].is_some_and(|right| {
            u64::from(right.buttons_pressed) & touch_plus_buttons::THUMBSTICK_CLICK != 0
        });
        if desktop_showing
            && !self.open
            && !self.watch.is_expanded()
            && gamepad_available
            && input.focused
        {
            if self.gamepad_combo.update(left_l3, right_r3, now_s) {
                self.set_gamepad_mode(!self.gamepad_mode, output);
            }
        } else {
            self.gamepad_combo.reset();
        }
        let touch_gamepad_live = self.gamepad_mode
            && gamepad_available
            && desktop_showing
            && !self.open
            && !self.watch.is_expanded()
            && input.focused;
        let gamepad_pointing = touch_gamepad_live.then(|| {
            let mut muted = *input;
            muted.aim = [None; 2];
            muted.inputs = [None; 2];
            muted
        });
        let input = gamepad_pointing.as_ref().unwrap_or(input);
        // Menu (≡) belongs to SnailXR while the overlay exists or space drag
        // is on: the game never sees it (VRChat would get ApplicationMenu).
        // The right stick click belongs to SnailXR too (menu hold, desktop
        // mode), but only where the overlay exists.
        self.gate.set_hidden_buttons([
            if menu_owned { MENU } else { 0 },
            if overlay_supported { STICK_CLICK } else { 0 },
        ]);
        let left_menu_held = raw.inputs[LEFT].is_some_and(|left| left.buttons_pressed & MENU != 0);
        self.menu_button.set_drag_enabled(drag_on, left_menu_held);
        if !self.streamers.space_drag_session {
            self.space_drag.clear();
        } else if self.space_drag_was_on && !drag_on {
            // Switched off: the PC puts the world back.
            self.space_drag.release();
            self.space_drag.request_reset(now);
        }
        self.space_drag_was_on = drag_on;
        let menu_tapped =
            if self.open || input.desktop_shape.is_some() || !menu_owned || touch_gamepad_live {
                self.menu_button.reset(left_menu_held);
                self.space_drag.release();
                false
            } else {
                match raw.inputs[LEFT].filter(|_| input.focused) {
                    Some(left) => {
                        let pressed = left.buttons_pressed & MENU != 0;
                        let events = self.menu_button.update(now, pressed);
                        self.space_drag.feed(now, &events);
                        events
                            .into_iter()
                            .flatten()
                            .any(|event| event == MenuButtonEvent::Tap)
                    }
                    None => {
                        self.menu_button.reset(false);
                        self.space_drag.release();
                        false
                    }
                }
            };

        if (menu_tapped || toggle_vr_desktop_requested)
            && !self.open
            && input.desktop_shape.is_none()
            && overlay_supported
        {
            if self.vr_desktop_open {
                self.close_vr_desktop(output);
            } else {
                self.open_vr_desktop(input, output);
            }
        }

        if stick_tap
            && self.zen_enabled
            && !(left_l3 && right_r3)
            && !touch_gamepad_live
            && input.desktop_shape.is_none()
            && overlay_supported
        {
            self.set_desktop_mode(!self.desktop_mode, input, output);
        }

        let dt_clamped = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };

        let keyboard_supported = self
            .desktop
            .as_ref()
            .is_none_or(|desktop| desktop.keyboard_available());
        let text_input_supported = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.text_input_available());

        // Drain remote `TEXT_INPUT_V1` focus updates from local VR apps (e.g. Roblox).
        let remote_text_update = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.take_remote_text_input());
        if let Some(update) = remote_text_update {
            if update.open {
                let same_session = self.remote_text_session == Some(update.session_id);
                if same_session {
                    self.keyboard.sync_app_text(update.session_id, update.text);
                } else {
                    self.remote_text_session = Some(update.session_id);
                    self.keyboard.begin_app_text(
                        update.session_id,
                        update.multiline,
                        update.password,
                        update.text,
                    );
                }
                if !self.open && input.desktop_shape.is_none() && !self.vr_desktop_open {
                    self.open_standalone_keyboard(input, now_s);
                } else if !self.open {
                    self.keyboard_presence.show(now_s);
                    self.sync_keyboard_visual();
                }
            } else {
                self.remote_text_session = None;
                self.keyboard.end_app_text();
                if self.standalone_keyboard {
                    self.close_standalone_keyboard(false);
                } else {
                    self.sync_keyboard_visual();
                }
            }
        }

        if toggle_keyboard_requested {
            if !self.open && input.desktop_shape.is_none() && !self.vr_desktop_open {
                if self.standalone_keyboard {
                    self.close_standalone_keyboard(true);
                } else if keyboard_supported || text_input_supported {
                    self.open_standalone_keyboard(input, now_s);
                }
            } else if !self.keyboard_presence.toggle(now_s) {
                self.release_keyboard();
            }
        }

        let empty_presence = PresenceFrame {
            keyboard: None,
            bubble: None,
            accepts_keyboard_input: false,
            accepts_bubble_input: false,
        };
        self.sync_games();
        if self.open || input.desktop_shape.is_none() {
            self.rest_games(input, dt_clamped, output);
        }
        if self.open {
            if self.standalone_keyboard {
                self.close_standalone_keyboard(true);
            }
            if self.vr_desktop_grab.take().is_some() {
                self.publish_vr_desktop(true);
            }
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.hand_triggers = [TriggerLatch::default(); 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.toolbar_pressed = [None; 2];
            self.keyboard_presence.set_bubble_hovered(false, now_s);
            self.sync_keyboard_bubble_visual(false, 0.0);
            self.release_desktop_buttons();
            self.release_keyboard();
            self.aim_filter.reset();
            output.forwarded_inputs = self.gate.forward(raw.inputs, true);
            if self.panel_generation != Some(input.reference_space_generation) {
                self.place_panel(input);
            }
            if self.arpa.is_some() {
                self.frame_arpa(input, dt, output);
            } else if input.goo_available && self.side_panel_open() {
                // A side panel covers the lens: the Rocío lens and drops hide.
                self.send_pointer(PointerInput {
                    position: None,
                    primary: false,
                    scroll: 0.0,
                });
            } else if input.goo_available {
                self.frame_rocio(input, dt, output);
            } else {
                output
                    .quads
                    .push(OverlayQuad::new(PANEL, self.panel_pose, PANEL_SIZE));
                self.point(input, dt, output);
            }
            if let Some(beam) = streamers.beam {
                output.quads.push(beam);
            }
            if let Some(cursor) = streamers.cursor {
                output.quads.push(cursor);
            }
        } else if let Some(shape) = input.desktop_shape {
            self.standalone_keyboard = false;
            self.standalone_keyboard_grab = None;
            // Every desktop laser (mouse, keyboard, bubble) uses the smoothed ray.
            let smoothed = self.aim_filter.smooth(input);
            let input = &smoothed;
            output.forwarded_inputs = if touch_gamepad_live {
                self.gate.forward_gated(raw.inputs, [HandGate::Blocked; 2])
            } else {
                self.gate.forward_gated(raw.inputs, watch.gates())
            };
            let (anchor, presence) = if keyboard_supported {
                let presence =
                    self.keyboard_presence
                        .step(dt_clamped, now_s, input.opacity_available);
                let anchor = KeyboardAnchor::below_desktop(shape);
                Self::push_keyboard_and_bubble_quads(anchor, presence, self.glass_blur, output);
                (Some(anchor), presence)
            } else {
                (None, empty_presence)
            };
            if !presence.accepts_keyboard_input {
                self.release_keyboard();
            }
            let kbd_hit = anchor
                .filter(|_| presence.accepts_keyboard_input)
                .map(|a| (a.kbd_pose, a.kbd_size));
            let bubble_hit = anchor
                .filter(|_| presence.accepts_bubble_input)
                .and_then(|a| {
                    presence.bubble.map(|b| {
                        let (pose, _, hit_size) = a.rendered_bubble(b);
                        (pose, hit_size)
                    })
                });
            let dock = self.place_dock(shape);
            let targets = classify_desktop_targets(
                input,
                shape,
                kbd_hit,
                bubble_hit,
                None,
                None,
                dock,
                self.games_target(),
            );
            self.point_desktop(input, anchor, presence, targets, dt, now_s, output, false);
        } else if self.vr_desktop_open {
            // Every desktop laser (mouse, keyboard, bubble, screen grab) uses the
            // smoothed ray.
            let smoothed = self.aim_filter.smooth(input);
            let input = &smoothed;
            if self.vr_desktop_generation != Some(input.reference_space_generation) {
                self.place_vr_desktop(input);
                self.publish_vr_desktop(true);
            }
            self.update_vr_desktop_anchor_pose(input);
            let presence = if keyboard_supported {
                self.keyboard_presence
                    .step(dt_clamped, now_s, input.opacity_available)
            } else {
                empty_presence
            };
            // Raycast both hands once against bubble -> toolbar -> keyboard -> screen so
            // grab, VRChat input blocking, entry masking, and two-handed routing
            // all agree on the exact same hits.
            let initial_shape = self.vr_desktop_shape();
            let initial_anchor = keyboard_supported
                .then(|| KeyboardAnchor::below_quad(self.vr_desktop_pose, self.vr_desktop_size));
            let initial_kbd_hit = initial_anchor
                .filter(|_| presence.accepts_keyboard_input)
                .map(|a| (a.kbd_pose, a.kbd_size));
            let initial_bubble_hit = initial_anchor
                .filter(|_| presence.accepts_bubble_input)
                .and_then(|a| {
                    presence.bubble.map(|b| {
                        let (pose, _, hit_size) = a.rendered_bubble(b);
                        (pose, hit_size)
                    })
                });
            let zen_hit = self.zen_bubble_visible().then(|| {
                let (pose, diameter) = zen::bubble_beside(initial_shape);
                (pose, [diameter; 2])
            });
            let base_tb_quad = self.vr_desktop_toolbar_quad();
            let (reveal_pose, reveal_size) = self.vr_desktop_toolbar_reveal_quad();
            let prev_tb_snapshot = self.toolbar_state();
            let mut top_zone_hover = false;
            let mut anchor_hover = false;
            let mut screen_hover = false;
            if input.focused {
                for hand in [LEFT, RIGHT] {
                    let Some(aim) = input.aim[hand] else {
                        continue;
                    };
                    let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    let screen_hit = geometry::ray_hit_desktop(aim.position, dir, initial_shape);
                    if geometry::ray_hit_quad(aim.position, dir, reveal_pose, reveal_size)
                        .filter(|h| h.inside)
                        .is_some_and(|h| {
                            screen_hit.is_none_or(|s| h.distance <= s.distance + 0.005)
                        })
                    {
                        top_zone_hover = true;
                    }
                    if self.toolbar_frame.accepts_input {
                        if let Some(hit) = geometry::ray_hit_quad(
                            aim.position,
                            dir,
                            base_tb_quad.0,
                            base_tb_quad.1,
                        )
                        .filter(|h| h.inside)
                        .filter(|h| screen_hit.is_none_or(|s| h.distance <= s.distance + 0.005))
                        {
                            let px = geometry::local_to_pixel(
                                hit.local,
                                base_tb_quad.1,
                                [
                                    desktop_toolbar::TOOLBAR_WIDTH,
                                    desktop_toolbar::TOOLBAR_HEIGHT,
                                ],
                            );
                            if desktop_toolbar::pointer_hits_surface_frame(
                                &prev_tb_snapshot,
                                self.toolbar_frame,
                                px[0],
                                px[1],
                            ) {
                                top_zone_hover = true;
                            }
                            match desktop_toolbar::hit_test_frame(
                                &prev_tb_snapshot,
                                self.toolbar_frame,
                                px[0],
                                px[1],
                            ) {
                                Some(
                                    desktop_toolbar::ToolbarHover::AnchorValve
                                    | desktop_toolbar::ToolbarHover::AnchorBridge
                                    | desktop_toolbar::ToolbarHover::Action(
                                        desktop_toolbar::ToolbarAction::SetAnchor(_),
                                    ),
                                ) => {
                                    anchor_hover = true;
                                }
                                Some(
                                    desktop_toolbar::ToolbarHover::ScreenValve
                                    | desktop_toolbar::ToolbarHover::ScreenBridge
                                    | desktop_toolbar::ToolbarHover::Action(
                                        desktop_toolbar::ToolbarAction::ToggleRotate
                                        | desktop_toolbar::ToolbarAction::ToggleLock
                                        | desktop_toolbar::ToolbarAction::ToggleCurve
                                        | desktop_toolbar::ToolbarAction::SetOpacity(_),
                                    ),
                                ) => {
                                    screen_hover = true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            screen_hover = screen_hover || self.toolbar_dragging_opacity.iter().any(|&d| d);
            let tb_active = top_zone_hover
                || self.vr_desktop_grab.is_some()
                || self.toolbar_dragging_opacity.iter().any(|&d| d);
            let tb_frame = self.toolbar_presence.step(
                tb_active,
                anchor_hover,
                screen_hover,
                dt_clamped,
                now_s,
            );
            self.toolbar_frame = tb_frame;
            let current_tb_snapshot = self.toolbar_state();
            let initial_toolbar_hit = tb_frame.accepts_input.then_some((
                base_tb_quad.0,
                base_tb_quad.1,
                &current_tb_snapshot,
                tb_frame,
            ));
            let dock = self.place_dock(initial_shape);
            let targets = classify_desktop_targets(
                input,
                initial_shape,
                initial_kbd_hit,
                initial_bubble_hit,
                zen_hit,
                initial_toolbar_hit,
                dock,
                None,
            );

            self.zen_hovered = targets
                .iter()
                .any(|target| matches!(target, DesktopTarget::Zen(_)));

            // Update Grab state (rising-edge grip while aiming at screen, keyboard
            // or bubble; release below GRAB_RELEASE). Defer beam emission until
            // after KEYBOARD / KEYBOARD_BUBBLE are pushed so the beam stays on top.
            let mut grab_beam: Option<OverlayQuad> = None;
            if let Some(mut grab) = self.vr_desktop_grab {
                let grip = input.inputs[grab.hand].map_or(0.0, |c| c.grip);
                let aim = input.aim[grab.hand].filter(|_| input.focused);
                if grip < GRAB_RELEASE || aim.is_none() {
                    self.vr_desktop_grab = None;
                    self.capture_vr_desktop_anchor_offset(input);
                    self.publish_vr_desktop(true);
                } else if let Some(aim) = aim {
                    if let Some(ctrl) = input.inputs[grab.hand].filter(|_| !grab.optical) {
                        let stick_y = ctrl.thumbstick[1];
                        let defl_y = ((stick_y.abs() - 0.25) / 0.75).max(0.0);
                        if defl_y > 0.0 {
                            grab.distance = (grab.distance
                                + stick_y.signum() * defl_y * GRAB_DISTANCE_SPEED * dt_clamped)
                                .clamp(VR_DESKTOP_MIN_DIST, VR_DESKTOP_MAX_DIST);
                        }
                        let stick_x = ctrl.thumbstick[0];
                        let defl_x = ((stick_x.abs() - 0.25) / 0.75).max(0.0);
                        if defl_x > 0.0 {
                            if grab.free_rotate {
                                let roll_delta =
                                    -stick_x.signum() * defl_x * GRAB_ROLL_SPEED * dt_clamped;
                                grab.aim_to_screen_orient =
                                    geometry::normalize_quat(geometry::mul_quat(
                                        grab.aim_to_screen_orient,
                                        geometry::roll_rotation(roll_delta),
                                    ));
                            } else if self.vr_desktop_size[0] > 1e-3
                                && self.vr_desktop_size[1] > 1e-3
                            {
                                let old_w = self.vr_desktop_size[0];
                                let aspect = old_w / self.vr_desktop_size[1];
                                // Growing is capped by how close the screen is to the head.
                                let head_pos = input.head.map_or([0.0; 3], |h| h.position);
                                let near = geometry::length(geometry::sub(
                                    self.vr_desktop_pose.position,
                                    head_pos,
                                ));
                                let widest = (near * VR_DESKTOP_MAX_WIDTH_PER_M)
                                    .clamp(VR_DESKTOP_MIN_WIDTH, VR_DESKTOP_MAX_WIDTH)
                                    .max(old_w.min(VR_DESKTOP_MAX_WIDTH));
                                let new_w = (old_w
                                    + stick_x.signum() * defl_x * GRAB_RESIZE_SPEED * dt_clamped)
                                    .clamp(VR_DESKTOP_MIN_WIDTH, widest);
                                let scale = new_w / old_w;
                                self.vr_desktop_size = [new_w, new_w / aspect];
                                for component in &mut grab.local_offset {
                                    *component *= scale;
                                }
                            }
                        }
                    }
                    let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    let target_hit =
                        geometry::add(aim.position, geometry::scale(dir, grab.distance));
                    let head = input.head.unwrap_or(RigidPose::IDENTITY);
                    let min_head_dist = vr_desktop_min_head_dist(self.vr_desktop_size[0]);
                    self.vr_desktop_pose = if grab.free_rotate {
                        let new_orient = geometry::normalize_quat(geometry::mul_quat(
                            aim.orientation,
                            grab.aim_to_screen_orient,
                        ));
                        let offset_world = geometry::rotate(new_orient, grab.local_offset);
                        let mut new_pos = geometry::sub(target_hit, offset_world);
                        let from_head = geometry::sub(new_pos, head.position);
                        let head_dist = geometry::length(from_head);
                        if head_dist < min_head_dist {
                            let push_dir = geometry::normalize(from_head)
                                .or_else(|| {
                                    geometry::normalize(geometry::sub(
                                        self.vr_desktop_pose.position,
                                        head.position,
                                    ))
                                })
                                .unwrap_or([0.0, 0.0, -1.0]);
                            new_pos = geometry::add(
                                head.position,
                                geometry::scale(push_dir, min_head_dist),
                            );
                        }
                        RigidPose {
                            position: new_pos,
                            orientation: new_orient,
                        }
                    } else {
                        geometry::solve_head_facing_grab(
                            target_hit,
                            head,
                            grab.local_offset,
                            min_head_dist,
                            geometry::sub(self.vr_desktop_pose.position, head.position),
                        )
                    };
                    self.vr_desktop_grab = Some(grab);
                    self.publish_vr_desktop(false);

                    let eye = input.head.map_or([0.0; 3], |h| h.position);
                    if let Some((pose, length)) = geometry::beam_pose(aim.position, target_hit, eye)
                    {
                        grab_beam = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                    }
                }
            } else if input.focused && !self.vr_desktop_locked {
                for hand in [RIGHT, LEFT] {
                    // Rising-edge grip prevents sweeping a VRChat Fist gesture across
                    // the screen, keyboard or bubble from unintentionally yanking them.
                    if grip_pressed[hand] && !self.prev_grip_pressed[hand] {
                        if let Some((distance, point)) = targets[hand].grab_hit() {
                            let local_offset = geometry::rotate(
                                geometry::conjugate(self.vr_desktop_pose.orientation),
                                geometry::sub(point, self.vr_desktop_pose.position),
                            );
                            let aim_to_screen_orient =
                                input.aim[hand].map_or([0.0, 0.0, 0.0, 1.0], |aim| {
                                    geometry::normalize_quat(geometry::mul_quat(
                                        geometry::conjugate(aim.orientation),
                                        self.vr_desktop_pose.orientation,
                                    ))
                                });
                            self.vr_desktop_grab = Some(VrDesktopGrab {
                                hand,
                                distance: distance.clamp(VR_DESKTOP_MIN_DIST, VR_DESKTOP_MAX_DIST),
                                local_offset,
                                aim_to_screen_orient,
                                free_rotate: self.vr_desktop_free_orient,
                                optical: input.optical_hands[hand].is_some(),
                            });
                            self.release_desktop_pointer();
                            self.release_keyboard();
                            let controller = if hand == LEFT {
                                ControllerId::LEFT
                            } else {
                                ControllerId::RIGHT
                            };
                            self.emit_haptic(output, controller, 0.22, 10);
                            if let Some(aim) = input.aim[hand] {
                                let eye = input.head.map_or([0.0; 3], |h| h.position);
                                if let Some((pose, length)) =
                                    geometry::beam_pose(aim.position, point, eye)
                                {
                                    grab_beam =
                                        Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                                }
                            }
                            break;
                        }
                    }
                }
            }

            let grabbing_hand = self.vr_desktop_grab.map(|g| g.hand);
            let click_active_hand = (self.desktop_left
                || self.desktop_right
                || self.desktop_middle
                || self.click.is_engaged())
            .then_some(self.click_hand)
            .flatten();
            let gates = watch.gates();
            let gates = [LEFT, RIGHT].map(|hand| {
                if touch_gamepad_live
                    || targets[hand].is_any_hit()
                    || grabbing_hand == Some(hand)
                    || click_active_hand == Some(hand)
                    || self.toolbar_dragging_opacity[hand]
                {
                    HandGate::Blocked
                } else {
                    gates[hand]
                }
            });
            output.forwarded_inputs = self.gate.forward_gated(raw.inputs, gates);

            // Recompute keyboard & bubble anchor after any grab movement so both
            // stay rigidly anchored beneath the desktop screen on the same frame,
            // and compose KEYBOARD / KEYBOARD_BUBBLE before BEAM/CURSOR.
            let post_anchor = keyboard_supported
                .then(|| KeyboardAnchor::below_quad(self.vr_desktop_pose, self.vr_desktop_size));
            if let Some(anchor) = post_anchor {
                Self::push_keyboard_and_bubble_quads(anchor, presence, self.glass_blur, output);
            }
            if self.zen_bubble_visible() {
                let (pose, diameter) = zen::bubble_beside(self.vr_desktop_shape());
                output
                    .quads
                    .push(OverlayQuad::new(ZEN_BUBBLE, pose, [diameter; 2]));
            }
            if tb_frame.visible {
                let (base_tb_pose, base_tb_size) = self.vr_desktop_toolbar_quad();
                if use_goo_toolbar {
                    if let Some(atlas) = &self.toolbar_atlas {
                        let key = (
                            atlas.image.revision,
                            tb_frame.reveal_step,
                            tb_frame.anchor_step,
                            tb_frame.screen_step,
                        );
                        let tb_animating = self.toolbar_presence.animating(now_s);
                        let uniforms = match self.toolbar_uniforms {
                            Some((cached_key, u)) if cached_key == key && !tb_animating => u,
                            _ => {
                                let u = desktop_toolbar::scene(
                                    &current_tb_snapshot,
                                    &atlas.layout,
                                    tb_frame,
                                )
                                .uniforms();
                                if !tb_animating {
                                    self.toolbar_uniforms = Some((key, u));
                                } else {
                                    self.toolbar_uniforms = None;
                                }
                                u
                            }
                        };
                        output.goo.push(GooQuad {
                            layer: GOO_TOOLBAR,
                            pose: base_tb_pose,
                            size: base_tb_size,
                            uniforms,
                            brightness: 1.0,
                        });
                    } else {
                        output
                            .quads
                            .push(OverlayQuad::new(TOOLBAR, base_tb_pose, base_tb_size));
                    }
                } else {
                    output
                        .quads
                        .push(OverlayQuad::new(TOOLBAR, base_tb_pose, base_tb_size));
                }
                if self.glass_blur && tb_frame.reveal > 0.25 {
                    let tb_state = self.toolbar_state();
                    for (rect, r) in vision_toolbar::blur_rects(&tb_state, tb_frame) {
                        if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                            output.glass_blur_quads.push(Self::subrect_blur_quad(
                                base_tb_pose,
                                base_tb_size,
                                (
                                    desktop_toolbar::TOOLBAR_WIDTH,
                                    desktop_toolbar::TOOLBAR_HEIGHT,
                                ),
                                rect,
                                r,
                            ));
                        }
                    }
                }
            }
            if !presence.accepts_keyboard_input {
                self.release_keyboard();
            }
            if let Some(beam) = grab_beam {
                output.quads.push(beam);
            }

            if self.vr_desktop_grab.is_none() {
                for hand in [LEFT, RIGHT] {
                    let aiming = targets[hand].is_any_hit() || self.toolbar_dragging_opacity[hand];
                    let raw_mask = entry_button_mask(input.inputs[hand]);
                    if aiming && !self.vr_was_aiming[hand] {
                        self.vr_entry_blocked_mask[hand] = raw_mask;
                    } else if aiming {
                        self.vr_entry_blocked_mask[hand] &= raw_mask;
                    } else {
                        self.vr_entry_blocked_mask[hand] = 0;
                    }
                    self.vr_was_aiming[hand] = aiming;
                }
                self.point_desktop(
                    input,
                    post_anchor,
                    presence,
                    targets,
                    dt,
                    now_s,
                    output,
                    true,
                );
            } else {
                self.vr_was_aiming = [false; 2];
                self.vr_entry_blocked_mask = [0; 2];
                self.hand_triggers = [TriggerLatch::default(); 2];
                self.toolbar_dragging_opacity = [false; 2];
                self.toolbar_hovered = [None; 2];
                self.keyboard_presence.set_bubble_hovered(false, now_s);
                self.sync_keyboard_bubble_visual(false, 0.0);
                self.release_desktop_pointer();
                self.release_keyboard();
            }
            self.sync_toolbar_visual(use_goo_toolbar);
        } else if self.standalone_keyboard {
            let smoothed = self.aim_filter.smooth(input);
            let input = &smoothed;
            if self.standalone_keyboard_generation != Some(input.reference_space_generation) {
                self.place_standalone_keyboard(input);
            }
            let presence = self
                .keyboard_presence
                .step(dt_clamped, now_s, input.opacity_available);
            if presence.keyboard.is_none() && !presence.accepts_keyboard_input {
                if let (Some(session_id), Some(desktop)) =
                    (self.keyboard.app_text_session(), &self.desktop)
                {
                    desktop.push_text_input_event(
                        session_id,
                        snail_protocol::TextInputAction::Dismiss,
                        String::new(),
                    );
                }
                self.standalone_keyboard = false;
                self.standalone_keyboard_grab = None;
                self.release_keyboard();
                output.forwarded_inputs = if touch_gamepad_live {
                    self.gate.forward_gated(raw.inputs, [HandGate::Blocked; 2])
                } else {
                    self.gate.forward_gated(raw.inputs, watch.gates())
                };
            } else {
                let mut hits: [Option<(geometry::QuadHit, [f32; 2])>; 2] = [None; 2];
                if input.focused && presence.accepts_keyboard_input {
                    for hand in [LEFT, RIGHT] {
                        let Some(aim) = input.aim[hand] else {
                            continue;
                        };
                        let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                        if let Some(hit) = geometry::ray_hit_quad(
                            aim.position,
                            dir,
                            self.standalone_keyboard_pose,
                            self.standalone_keyboard_size,
                        )
                        .filter(|h| h.inside)
                        {
                            let px = geometry::local_to_pixel(
                                hit.local,
                                self.standalone_keyboard_size,
                                [keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT],
                            );
                            hits[hand] = Some((hit, px));
                        }
                    }
                }

                // Grip-grab to reposition the floating keyboard comfortably in 3D space.
                let mut grab_beam: Option<OverlayQuad> = None;
                if let Some(mut grab) = self.standalone_keyboard_grab {
                    let grip = input.inputs[grab.hand].map_or(0.0, |c| c.grip);
                    let aim = input.aim[grab.hand].filter(|_| input.focused);
                    if grip < GRAB_RELEASE || aim.is_none() {
                        self.standalone_keyboard_grab = None;
                    } else if let Some(aim) = aim {
                        if let Some(ctrl) = input.inputs[grab.hand].filter(|_| !grab.optical) {
                            let stick_y = ctrl.thumbstick[1];
                            let defl_y = ((stick_y.abs() - 0.25) / 0.75).max(0.0);
                            if defl_y > 0.0 {
                                grab.distance = (grab.distance
                                    + stick_y.signum() * defl_y * GRAB_DISTANCE_SPEED * dt_clamped)
                                    .clamp(0.45, 2.0);
                            }
                        }
                        let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                        let target_hit =
                            geometry::add(aim.position, geometry::scale(dir, grab.distance));
                        let head = input.head.unwrap_or(RigidPose::IDENTITY);
                        let solved = geometry::solve_head_facing_grab(
                            target_hit,
                            head,
                            grab.local_offset,
                            0.40,
                            geometry::sub(self.standalone_keyboard_pose.position, head.position),
                        );
                        self.standalone_keyboard_pose = RigidPose {
                            position: solved.position,
                            orientation: geometry::normalize_quat(geometry::mul_quat(
                                solved.orientation,
                                geometry::pitch_rotation(-18.0 * core::f32::consts::PI / 180.0),
                            )),
                        };
                        self.standalone_keyboard_grab = Some(grab);
                        let eye = input.head.map_or([0.0; 3], |h| h.position);
                        if let Some((pose, length)) =
                            geometry::beam_pose(aim.position, target_hit, eye)
                        {
                            grab_beam = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                        }
                    }
                } else if input.focused {
                    for hand in [RIGHT, LEFT] {
                        if grip_pressed[hand] && !self.prev_grip_pressed[hand] {
                            if let Some((hit, _)) = hits[hand] {
                                let local_offset = geometry::rotate(
                                    geometry::conjugate(self.standalone_keyboard_pose.orientation),
                                    geometry::sub(
                                        hit.point,
                                        self.standalone_keyboard_pose.position,
                                    ),
                                );
                                self.standalone_keyboard_grab = Some(VrDesktopGrab {
                                    hand,
                                    distance: hit.distance.clamp(0.45, 2.0),
                                    local_offset,
                                    aim_to_screen_orient: [0.0, 0.0, 0.0, 1.0],
                                    free_rotate: false,
                                    optical: input.optical_hands[hand].is_some(),
                                });
                                self.release_keyboard();
                                let controller = if hand == LEFT {
                                    ControllerId::LEFT
                                } else {
                                    ControllerId::RIGHT
                                };
                                self.emit_haptic(output, controller, 0.22, 10);
                                break;
                            }
                        }
                    }
                }

                let grabbing_hand = self.standalone_keyboard_grab.map(|g| g.hand);
                let base_gates = watch.gates();
                let gates = [LEFT, RIGHT].map(|hand| {
                    if touch_gamepad_live || hits[hand].is_some() || grabbing_hand == Some(hand) {
                        HandGate::Blocked
                    } else {
                        base_gates[hand]
                    }
                });
                output.forwarded_inputs = self.gate.forward_gated(raw.inputs, gates);

                let anchor = KeyboardAnchor::standalone(
                    self.standalone_keyboard_pose,
                    self.standalone_keyboard_size,
                );
                Self::push_standalone_keyboard_quad(anchor, presence, self.glass_blur, output);
                if let Some(beam) = grab_beam {
                    output.quads.push(beam);
                }

                if self.standalone_keyboard_grab.is_none() {
                    for hand in [LEFT, RIGHT] {
                        let aiming = hits[hand].is_some();
                        let raw_mask = entry_button_mask(input.inputs[hand]);
                        if aiming && !self.vr_was_aiming[hand] {
                            self.vr_entry_blocked_mask[hand] = raw_mask;
                        } else if aiming {
                            self.vr_entry_blocked_mask[hand] &= raw_mask;
                        } else {
                            self.vr_entry_blocked_mask[hand] = 0;
                        }
                        self.vr_was_aiming[hand] = aiming;
                    }
                    self.point_standalone_keyboard(input, anchor, presence, hits, dt, output);
                } else {
                    self.vr_was_aiming = [false; 2];
                    self.vr_entry_blocked_mask = [0; 2];
                    self.hand_triggers = [TriggerLatch::default(); 2];
                    self.release_keyboard();
                }
            }
        } else {
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.hand_triggers = [TriggerLatch::default(); 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.toolbar_pressed = [None; 2];
            self.keyboard_presence.set_bubble_hovered(false, now_s);
            self.sync_keyboard_bubble_visual(false, 0.0);
            output.forwarded_inputs = if touch_gamepad_live {
                self.gate.forward_gated(raw.inputs, [HandGate::Blocked; 2])
            } else {
                self.gate.forward_gated(raw.inputs, watch.gates())
            };
            self.release_desktop_pointer();
            self.release_keyboard();
            self.aim_filter.reset();
        }
        self.prev_grip_pressed = grip_pressed;
        if let Some(fill) = gesture.ring {
            self.ring(raw, fill, output);
        }
        if self.open {
            output.goo.extend(streamers.quad);
        }
        output.foreground_goo.extend(watch.quad);
        if self.glass_blur {
            if let Some(wq) = watch.quad {
                let appear = self.watch.appear_progress(now_s);
                let morph = self.watch.morph_progress(now_s);
                let expanded = self.watch.is_expanded();
                let inbox_open = self.watch.is_inbox_open();
                let inbox = self.watch.inbox_progress(now_s);
                let blur_ready = appear > 0.72
                    && ((!expanded && morph < 0.15)
                        || (expanded
                            && morph > 0.78
                            && ((inbox_open && inbox > 0.75) || (!inbox_open && inbox < 0.25))));
                if blur_ready {
                    let has_media = self
                        .overlay_ex
                        .as_ref()
                        .is_some_and(|ex| ex.telemetry().has_media());
                    let media_island_visible =
                        has_media && self.watch.media_island_progress(now_s) > 0.65;
                    for (rect, r) in vision_watch::blur_rects(
                        expanded,
                        inbox_open,
                        self.watch.is_perf_open(),
                        self.watch.is_perf_pinned(),
                        self.watch.config().layout,
                        media_island_visible,
                    ) {
                        if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                            output.glass_blur_quads.push(Self::subrect_blur_quad(
                                wq.pose,
                                wq.size,
                                watch::WATCH_SIZE_PX,
                                rect,
                                r,
                            ));
                        }
                    }
                }
            }
        }
        if !self.open
            && input.opacity_available
            && self.arpa.is_some()
            && arpa::vision_draw::ENABLED
        {
            let p = if self.panel_presence.is_settled(now_s, 0.002) {
                self.panel_presence.target()
            } else {
                self.panel_presence.value(now_s).clamp(0.0, 1.0)
            };
            if p > 0.01 {
                let sc = 0.95 + 0.05 * p;
                let dz = -0.022 * (1.0 - p);
                let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
                let pose = RigidPose {
                    position: geometry::add(self.panel_pose.position, geometry::scale(normal, dz)),
                    orientation: self.panel_pose.orientation,
                };
                let size = [arpa::stage::PANEL_M[0] * sc, arpa::stage::PANEL_M[1] * sc];
                output
                    .quads
                    .push(OverlayQuad::new(PANEL, pose, size).with_opacity(p));
                if self.glass_blur {
                    Self::push_arpa_blur_quads(pose, size, sc, p, &mut output.glass_blur_quads);
                }
            }
        }
        if let Some(motion) = self.toast_ctrl.motion(now_s, self.reduce_motion) {
            if motion.opacity > 0.01 {
                if self.toast_pose.is_none()
                    || self.toast_generation != Some(raw.reference_space_generation)
                {
                    if let Some(head) = raw.head {
                        self.toast_pose = Some(geometry::place_in_gaze(head, 1.05, -0.25));
                        self.toast_generation = Some(raw.reference_space_generation);
                    }
                }
                if let Some(base) = self.toast_pose {
                    let up = geometry::rotate(base.orientation, [0.0, 1.0, 0.0]);
                    let pose = RigidPose {
                        position: geometry::add(
                            base.position,
                            geometry::scale(up, motion.slide_y_m),
                        ),
                        orientation: base.orientation,
                    };
                    let size = [
                        toast::TOAST_SIZE_M[0] * motion.scale,
                        toast::TOAST_SIZE_M[1] * motion.scale,
                    ];
                    output
                        .foreground_quads
                        .push(OverlayQuad::new(TOAST, pose, size).with_opacity(motion.opacity));
                    if self.glass_blur
                        && motion.opacity > 0.25
                        && output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS
                    {
                        output.glass_blur_quads.push(Self::subrect_blur_quad(
                            pose,
                            size,
                            (toast::TOAST_WIDTH, toast::TOAST_HEIGHT),
                            Rect::new(
                                10.0,
                                10.0,
                                toast::TOAST_WIDTH as f32 - 20.0,
                                toast::TOAST_HEIGHT as f32 - 20.0,
                            ),
                            28.0,
                        ));
                    }
                }
            }
        } else {
            self.toast_pose = None;
            self.toast_generation = None;
        }
        self.frame_zen(dt_clamped, input, output);
        // The system asks for leave the first time the wireframe is on.
        let measured = self.room_depth
            && self.passthrough.mode == crate::settings::RoomMode::Wireframe
            && permission::granted(Permission::Scene, self.room_mix.is_on());
        let room = room_mix::RoomFrame {
            depth: measured,
            allowed: self.room_available && self.sleep_dim.target.is_none(),
            windows: self.room_windows,
            head: input.head,
            placing: self.watch.is_expanded(),
        };
        self.room_mix
            .step(dt_clamped, &self.passthrough, room, output);
        self.request_desktop_layer(input, output);
        if let Some(desktop) = &self.desktop {
            let touch_gp = touch_gamepad_live.then(|| gamepad::map_touch_to_gamepad(raw.inputs));
            let android_gp = gamepad_available
                .then_some(raw.android_gamepad)
                .flatten()
                .map(gamepad::from_android_snapshot);
            let merged = gamepad::merge_gamepad(touch_gp, android_gp);
            match merged {
                Some(state) if !state.is_neutral() || touch_gamepad_live => {
                    if self.gamepad_last_sent != Some(state) || touch_gamepad_live {
                        desktop.push_gamepad_realtime(state);
                        self.gamepad_last_sent = Some(state);
                        self.gamepad_was_active = true;
                    }
                }
                Some(neutral) if self.gamepad_was_active => {
                    desktop.push_gamepad_reliable(neutral);
                    self.gamepad_last_sent = Some(neutral);
                    self.gamepad_was_active = false;
                }
                _ if self.gamepad_was_active => {
                    desktop.push_gamepad_reliable(snail_protocol::GamepadState::default());
                    self.gamepad_last_sent = None;
                    self.gamepad_was_active = false;
                }
                _ => {}
            }
        }
        self.append_space_drag_bits(now, output);
        self.apply_brightness(dt, output);
    }

    fn surface_layer_created(
        &mut self,
        window: snail_openxr_client::NativeWindow,
        width: u32,
        height: u32,
    ) {
        if let Some(desktop) = &self.desktop {
            desktop.layer().set_window(Some((window, width, height)));
        }
    }

    fn surface_layer_destroyed(&mut self) {
        if let Some(desktop) = &self.desktop {
            if !desktop
                .layer()
                .clear_window_and_wait(std::time::Duration::from_millis(100))
            {
                log::warn!("SnailXR desktop layer decoder did not release window within 100 ms");
            }
        }
    }

    fn surface_layer_unavailable(&mut self) {
        if let Some(desktop) = &self.desktop {
            log::warn!("SnailXR OpenXR surface layer unavailable; falling back to PC compositing");
            desktop.layer().mark_unavailable();
        }
    }

    /// The standalone desktop recentres where the user looks, like the
    /// in-VR screen and the menu (gaze recenter plan §2): upright it keeps
    /// the head's heading on the horizon, lying down it follows the gaze.
    fn desktop_anchor(&self, head: RigidPose) -> RigidPose {
        RigidPose {
            position: head.position,
            orientation: geometry::place_in_gaze(head, 1.0, 0.0).orientation,
        }
    }

    fn latest_image(&mut self, layer: usize, uploaded_revision: u64) -> Option<Arc<OverlayImage>> {
        let newer =
            |image: Arc<OverlayImage>| (image.revision > uploaded_revision).then_some(image);
        match layer {
            PANEL => self.renderer.panel_image().and_then(newer),
            RING => self
                .renderer
                .ring_image()
                .and_then(|(_, image)| newer(image)),
            BEAM | BEAM_2 => newer(self.beam.clone()),
            CURSOR | CURSOR_2 => newer(self.cursor.clone()),
            KEYBOARD => self.renderer.keyboard_image().and_then(newer),
            KEYBOARD_BUBBLE => self.renderer.keyboard_bubble_image().and_then(newer),
            TOOLBAR => self.renderer.toolbar_image().and_then(newer),
            TOAST => self.renderer.toast_image().and_then(newer),
            ZEN_BUBBLE => self.renderer.zen_bubble_image().and_then(newer),
            GAMES => self
                .games_image
                .as_ref()
                .map(|games| games.image.clone())
                .and_then(newer),
            DOCK => self.renderer.workspace_dock_image().and_then(newer),
            layer if layer == self.tag_layer() => self.tag_image().and_then(newer),
            _ => {
                let images = self.arpa.as_ref()?.strokes.images()?;
                let image = images.get(layer.checked_sub(STROKES)?)?;
                newer(image.clone())
            }
        }
    }
}

pub(super) fn image_from(canvas: &Canvas) -> OverlayImage {
    let bounds = canvas.bounds();
    OverlayImage {
        width: bounds.w as u32,
        height: bounds.h as u32,
        revision: 1,
        rgba: canvas.as_bytes().to_vec(),
    }
}

/// Soft white line, brightest at the tip (row 0) and fading to the controller.
pub(super) fn beam_image() -> OverlayImage {
    let [width, height] = BEAM_PIXELS;
    let mut canvas = Canvas::new(width, height);
    let half = width as f32 * 0.5;
    for y in 0..height {
        let along = 1.0 - y as f32 / (height - 1) as f32;
        let row_alpha = 0.15 + 0.75 * along;
        for x in 0..width {
            let across = 1.0 - ((x as f32 + 0.5 - half).abs() / half);
            let alpha = row_alpha * across.max(0.0).powf(1.5);
            let color = Color::WHITE.with_alpha((alpha * 255.0).round() as u8);
            canvas.fill_rect(Rect::new(x as f32, y as f32, 1.0, 1.0), color);
        }
    }
    image_from(&canvas)
}

/// White dot with a dark rim, readable on light and dark widgets.
pub(super) fn cursor_image() -> OverlayImage {
    let mut canvas = Canvas::new(CURSOR_PIXELS, CURSOR_PIXELS);
    let center = Point::new(CURSOR_PIXELS as f32 * 0.5, CURSOR_PIXELS as f32 * 0.5);
    canvas.fill_circle(center, 20.0, Color::BLACK.with_alpha(150));
    canvas.fill_circle(center, 14.0, Color::WHITE);
    image_from(&canvas)
}

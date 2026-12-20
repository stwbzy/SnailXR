//! The room through the cameras: on or off, fading in and out, where the
//! window stands, and how it shares the view with zen mode (which has its own
//! room scene).

use snail_openxr_client::{
    OverlayFrameOutput, PassthroughRequest, PassthroughWindow, RigidPose, RoomTones,
};

use crate::settings::{PassthroughSettings, RoomMode};

const FADE_S: f32 = 0.35;
/// Intensity at which the room looks as its colours are meant to.
const USUAL_INTENSITY: f32 = 75.0;
/// Height of the window over its width.
const WINDOW_ASPECT: f32 = 10.0 / 16.0;

/// Where the window was put from: the eyes and the way they faced, level.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    eye: [f32; 3],
    yaw: f32,
}

impl Anchor {
    fn of(head: RigidPose) -> Self {
        let [x, y, z, w] = head.orientation;
        let mut forward = [-2.0 * (x * z + w * y), 2.0 * (x * x + y * y) - 1.0];
        // Looking straight up or down, the top of the head tells the way.
        if forward[0].hypot(forward[1]) < 0.2 {
            let down = y * z - w * x > 0.0;
            let sign = if down { 1.0 } else { -1.0 };
            forward = [sign * 2.0 * (x * y - w * z), sign * 2.0 * (y * z + w * x)];
        }
        Self {
            eye: head.position,
            yaw: (-forward[0]).atan2(-forward[1]),
        }
    }

    /// The window of `settings` seen from here, facing the eyes.
    fn window(self, settings: &PassthroughSettings) -> PassthroughWindow {
        let distance = f32::from(settings.window_distance_cm) / 100.0;
        let width = f32::from(settings.window_width_cm) / 100.0;
        let pitch = f32::from(settings.window_height_deg).to_radians();
        let (yaw_sin, yaw_cos) = self.yaw.sin_cos();
        let level = distance * pitch.cos();
        let (s1, c1) = (self.yaw * 0.5).sin_cos();
        let (s2, c2) = (pitch * 0.5).sin_cos();
        PassthroughWindow {
            pose: RigidPose {
                position: [
                    self.eye[0] - yaw_sin * level,
                    self.eye[1] + distance * pitch.sin(),
                    self.eye[2] - yaw_cos * level,
                ],
                // Turned by the yaw, then tipped by the pitch.
                orientation: [c1 * s2, s1 * c2, -s1 * s2, c1 * c2],
            },
            size: [width, width * WINDOW_ASPECT],
        }
    }
}

/// What the headset and the user allow this frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RoomFrame {
    /// False while the room must not show (sleeping, no passthrough).
    pub allowed: bool,
    /// The runtime can show windows; without it every mode is a mix.
    pub windows: bool,
    /// The depth sensor can measure the room, and may. Without it the
    /// wireframe is the edges the cameras see, which need light.
    pub depth: bool,
    pub head: Option<RigidPose>,
    /// The window follows the head: the watch is still open.
    pub placing: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RoomMix {
    on: bool,
    /// Fade, `0` to `1`.
    level: f32,
    anchor: Option<Anchor>,
}

impl RoomMix {
    /// Whether the user has it on (shown or not).
    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// Called by the watch bubble or horizontal slider.
    pub(crate) fn set_on(&mut self, on: bool) {
        if self.on == on {
            return;
        }
        self.on = on;
        if self.on {
            // Switched on again, the window is put anew.
            self.anchor = None;
        }
    }

    /// Called by the watch bubble.
    pub(crate) fn toggle(&mut self) {
        self.set_on(!self.on);
    }

    /// Adds the room to the frame, after zen has said what it wants.
    pub(crate) fn step(
        &mut self,
        dt: f32,
        settings: &PassthroughSettings,
        frame: RoomFrame,
        output: &mut OverlayFrameOutput,
    ) {
        let dt = dt.clamp(0.0, 0.25);
        let towards = if self.on && frame.allowed { dt } else { -dt };
        self.level = (self.level + towards / FADE_S).clamp(0.0, 1.0);
        let level = self.level * self.level * (3.0 - 2.0 * self.level);
        let windowed = frame.windows && settings.mode == RoomMode::Window;
        if !windowed {
            self.anchor = None;
        } else if self.on && (frame.placing || self.anchor.is_none()) {
            self.anchor = frame.head.map(Anchor::of).or(self.anchor);
        }
        if settings.mode == RoomMode::Wireframe {
            if output.passthrough.is_some() {
                return;
            }
            let sky_keep = 1.0 - output.sky.as_ref().map_or(0.0, |sky| sky.opacity);
            let edge_alpha = level * f32::from(settings.wireframe_edge_percent) / 100.0 * sky_keep;
            let bg_opacity = level * f32::from(settings.wireframe_bg_percent) / 100.0 * sky_keep;
            let shown = level * sky_keep;
            if frame.depth {
                if shown > 0.0 {
                    output.room_tones = Some(RoomTones {
                        opacity: shown,
                        strength: f32::from(settings.wireframe_edge_percent) / USUAL_INTENSITY,
                        squares: f32::from(settings.wireframe_squares_percent) / 100.0,
                        color: settings.wireframe_color.rgb(),
                        near_only: settings.wireframe_near_only,
                    });
                    // The sensor measures only while passthrough runs, also
                    // when none of its picture shows.
                    output.passthrough = Some(PassthroughRequest {
                        opacity: bg_opacity,
                        low_light_boost: settings.wireframe_low_light,
                        ..PassthroughRequest::default()
                    });
                }
                return;
            }
            if edge_alpha > 0.0 || bg_opacity > 0.0 {
                let [r, g, b] = settings.wireframe_color.rgb();
                output.passthrough = Some(PassthroughRequest {
                    opacity: bg_opacity,
                    hide_projection: false,
                    window: None,
                    edge_color: [r, g, b, edge_alpha],
                    low_light_boost: settings.wireframe_low_light,
                });
            }
            return;
        }
        let window = self
            .anchor
            .filter(|_| windowed)
            .map(|anchor| anchor.window(settings));
        let opacity = if windowed {
            // Not placed yet: nothing to show it on.
            if window.is_none() {
                return;
            }
            level
        } else {
            level * f32::from(settings.mix_percent) / 100.0
        };
        if opacity <= 0.0 {
            return;
        }
        if let Some(room) = &mut output.passthrough {
            // The zen room fading in or out: it already shows all around, and
            // never dimmer than the mix.
            if !windowed {
                room.opacity = room.opacity.max(opacity);
            }
            return;
        }
        // A painted zen scene takes over as it fades in.
        let opacity = opacity * (1.0 - output.sky.as_ref().map_or(0.0, |sky| sky.opacity));
        if opacity > 0.0 {
            output.passthrough = Some(PassthroughRequest {
                opacity,
                hide_projection: false,
                window,
                ..PassthroughRequest::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AHEAD: RigidPose = RigidPose {
        position: [0.0, 1.5, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };

    fn frame(allowed: bool) -> RoomFrame {
        RoomFrame {
            allowed,
            windows: true,
            depth: false,
            head: Some(AHEAD),
            placing: false,
        }
    }

    fn windowed() -> PassthroughSettings {
        PassthroughSettings {
            mode: RoomMode::Window,
            window_height_deg: 0,
            ..PassthroughSettings::default()
        }
    }

    fn run_with(
        mix: &mut RoomMix,
        settings: &PassthroughSettings,
        frame: RoomFrame,
        seconds: f32,
    ) -> Option<PassthroughRequest> {
        let mut output = OverlayFrameOutput::default();
        for _ in 0..(seconds * 60.0) as u32 {
            output = OverlayFrameOutput::default();
            mix.step(1.0 / 60.0, settings, frame, &mut output);
        }
        output.passthrough
    }

    fn run(mix: &mut RoomMix, allowed: bool, seconds: f32) -> Option<PassthroughRequest> {
        run_with(
            mix,
            &PassthroughSettings::default(),
            frame(allowed),
            seconds,
        )
    }

    #[test]
    fn off_until_switched_on_and_fades_both_ways() {
        let mut mix = RoomMix::default();
        assert!(run(&mut mix, true, 1.0).is_none());
        mix.toggle();
        let rising = run(&mut mix, true, 0.1).unwrap().opacity;
        let full = run(&mut mix, true, 1.0).unwrap();
        assert!(rising > 0.0 && rising < full.opacity);
        assert!((full.opacity - 0.25).abs() < 1e-4 && !full.hide_projection);
        assert!(full.window.is_none());
        mix.toggle();
        assert!(run(&mut mix, true, 1.0).is_none());
    }

    #[test]
    fn leaves_the_view_when_not_allowed_and_comes_back() {
        let mut mix = RoomMix::default();
        mix.toggle();
        assert!(run(&mut mix, true, 1.0).is_some());
        assert!(run(&mut mix, false, 1.0).is_none());
        assert!(run(&mut mix, true, 1.0).is_some());
    }

    fn wireframe() -> PassthroughSettings {
        PassthroughSettings {
            mode: RoomMode::Wireframe,
            ..PassthroughSettings::default()
        }
    }

    #[test]
    fn never_dims_the_zen_room() {
        for settings in [PassthroughSettings::default(), windowed(), wireframe()] {
            let mut mix = RoomMix::default();
            mix.toggle();
            run_with(&mut mix, &settings, frame(true), 1.0);
            let zen = PassthroughRequest {
                opacity: 1.0,
                hide_projection: true,
                window: None,
                ..PassthroughRequest::default()
            };
            let mut output = OverlayFrameOutput {
                passthrough: Some(zen),
                ..OverlayFrameOutput::default()
            };
            mix.step(0.016, &settings, frame(true), &mut output);
            assert_eq!(output.passthrough, Some(zen));
        }
    }

    #[test]
    fn wireframe_pure_outlines_fade_and_use_settings() {
        let mut mix = RoomMix::default();
        let settings = wireframe();
        assert!(run_with(&mut mix, &settings, frame(true), 1.0).is_none());
        mix.toggle();
        let rising = run_with(&mut mix, &settings, frame(true), 0.1).unwrap();
        let full = run_with(&mut mix, &settings, frame(true), 1.0).unwrap();
        assert!(rising.edge_color[3] > 0.0 && rising.edge_color[3] < full.edge_color[3]);
        assert!((full.opacity - 0.0).abs() < 1e-6);
        assert!((full.edge_color[3] - 0.75).abs() < 1e-4);
        assert_eq!(&full.edge_color[..3], &settings.wireframe_color.rgb()[..],);
        assert!(full.low_light_boost);
        assert!(!full.hide_projection);
        assert!(full.window.is_none());
        mix.toggle();
        assert!(run_with(&mut mix, &settings, frame(true), 1.0).is_none());
    }

    #[test]
    fn with_depth_the_wireframe_is_measured_and_keeps_passthrough_running() {
        let settings = PassthroughSettings {
            wireframe_near_only: true,
            ..wireframe()
        };
        let depth = RoomFrame {
            depth: true,
            ..frame(true)
        };
        let mut mix = RoomMix::default();
        let step = |mix: &mut RoomMix, seconds: f32| {
            let mut output = OverlayFrameOutput::default();
            for _ in 0..(seconds * 60.0) as u32 {
                output = OverlayFrameOutput::default();
                mix.step(1.0 / 60.0, &settings, depth, &mut output);
            }
            output
        };
        assert!(step(&mut mix, 1.0).room_tones.is_none());
        mix.toggle();
        let rising = step(&mut mix, 0.1).room_tones.unwrap();
        let full = step(&mut mix, 1.0);
        let tones = full.room_tones.unwrap();
        assert!(rising.opacity > 0.0 && rising.opacity < tones.opacity);
        assert!((tones.opacity - 1.0).abs() < 1e-4 && (tones.strength - 1.0).abs() < 1e-4);
        assert!((tones.squares - 0.2).abs() < 1e-4);
        assert!(tones.near_only && tones.color == settings.wireframe_color.rgb());
        // Asked for, but nothing of the cameras shows.
        assert!(!full.passthrough.unwrap().is_visible());
        mix.toggle();
        let off = step(&mut mix, 1.0);
        assert!(off.room_tones.is_none() && off.passthrough.is_none());
    }

    #[test]
    fn the_window_stands_where_the_head_faced_once_placed() {
        let mut mix = RoomMix::default();
        mix.toggle();
        // Facing left, a quarter turn.
        let half = std::f32::consts::FRAC_PI_4;
        let left = RigidPose {
            orientation: [0.0, half.sin(), 0.0, half.cos()],
            ..AHEAD
        };
        let placing = RoomFrame {
            head: Some(left),
            placing: true,
            ..frame(true)
        };
        run_with(&mut mix, &windowed(), placing, 0.5);
        // The watch closes and the head looks ahead: the window stays.
        let seen = run_with(&mut mix, &windowed(), frame(true), 0.5).unwrap();
        let window = seen.window.unwrap();
        assert!((seen.opacity - 1.0).abs() < 1e-4);
        let [x, y, z] = window.pose.position;
        assert!((x + 0.6).abs() < 1e-4 && (y - 1.5).abs() < 1e-4 && z.abs() < 1e-4);
        assert!((window.size[0] - 0.6).abs() < 1e-4 && window.size[1] < window.size[0]);
        // Switched off and on, it is put anew.
        mix.toggle();
        mix.toggle();
        let window = run_with(&mut mix, &windowed(), frame(true), 0.5)
            .and_then(|seen| seen.window)
            .unwrap();
        assert!(window.pose.position[0].abs() < 1e-4);
        assert!((window.pose.position[2] + 0.6).abs() < 1e-4);
    }

    #[test]
    fn a_low_window_is_below_the_eyes_and_tipped_towards_them() {
        let settings = PassthroughSettings {
            window_height_deg: -30,
            ..windowed()
        };
        let window = Anchor::of(AHEAD).window(&settings);
        let [x, y, z] = window.pose.position;
        assert!(x.abs() < 1e-4 && (y - 1.2).abs() < 1e-4 && z < -0.5);
        // Its front (+Z) points back up at the eyes.
        let [qx, qy, qz, qw] = window.pose.orientation;
        let front = [
            2.0 * (qx * qz + qw * qy),
            2.0 * (qy * qz - qw * qx),
            1.0 - 2.0 * (qx * qx + qy * qy),
        ];
        assert!(front[1] > 0.49 && front[2] > 0.86);
    }

    #[test]
    fn looking_down_still_finds_the_way_ahead() {
        let half = -0.74_f32;
        let down = RigidPose {
            orientation: [half.sin(), 0.0, 0.0, half.cos()],
            ..AHEAD
        };
        assert!(Anchor::of(down).yaw.abs() < 1e-3);
    }

    #[test]
    fn without_windows_the_window_mode_is_a_mix() {
        let mut mix = RoomMix::default();
        mix.toggle();
        let plain = RoomFrame {
            windows: false,
            ..frame(true)
        };
        let seen = run_with(&mut mix, &windowed(), plain, 1.0).unwrap();
        assert!(seen.window.is_none() && (seen.opacity - 0.25).abs() < 1e-4);
    }
}

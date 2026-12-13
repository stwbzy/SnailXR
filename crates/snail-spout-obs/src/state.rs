//! Pure parts of the source: which slot to show and which to give back, and
//! the checks on what the bridge sends.
#![forbid(unsafe_code)]

use snail_local_ipc::mirror::{MirrorConfig, MirrorMode, DRM_FORMAT_ABGR8888};

/// Most slots the source accepts (the C plugin's limit too).
pub const MAX_SLOTS: u32 = 8;
/// Largest side accepted.
pub const MAX_SIDE: u32 = 16_384;

/// `true` when `c` is a shared-memory layout this source can draw.
pub fn valid_config(c: &MirrorConfig) -> bool {
    if c.slots == 0 || c.slots > MAX_SLOTS {
        return false;
    }
    if c.width == 0 || c.height == 0 || c.width > MAX_SIDE || c.height > MAX_SIDE {
        return false;
    }
    if c.drm_fourcc != DRM_FORMAT_ABGR8888 || c.mode != MirrorMode::Shm || c.size == 0 {
        return false;
    }
    if u64::from(c.stride) < u64::from(c.width) * 4 {
        return false;
    }
    let Some(needed) = u64::from(c.stride).checked_mul(u64::from(c.height)) else {
        return false;
    };
    u64::from(c.offset)
        .checked_add(needed)
        .is_some_and(|end| end <= c.size)
}

/// A slot of one configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlotRef {
    pub generation: u32,
    pub slot: u32,
}

/// Which frame is waiting and which is on screen. A slot belongs to the
/// source from `Frame` until it is given back; every slot handed out here
/// must be sent back as `Release`.
#[derive(Debug, Default)]
pub struct FrameQueue {
    /// Newest frame not drawn yet.
    latest: Option<SlotRef>,
    /// The frame on screen.
    current: Option<SlotRef>,
}

/// What the graphics thread does this frame.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct RenderStep {
    /// Upload this slot before drawing.
    pub upload: Option<u32>,
    /// Draw this slot (the one just uploaded, or the previous one).
    pub draw: Option<u32>,
    /// Give these back.
    pub release: Vec<SlotRef>,
}

impl FrameQueue {
    /// A new frame arrived. Returns the waiting frame it replaces, never
    /// drawn, to give back at once.
    pub fn on_frame(&mut self, frame: SlotRef) -> Option<SlotRef> {
        let replaced = self.latest.filter(|old| *old != frame);
        self.latest = Some(frame);
        replaced
    }

    /// The graphics thread holds the buffers of `generation` with `slots`
    /// slots. A waiting frame of another generation is left for the next
    /// configuration, except that an out-of-range slot is given back.
    pub fn render(&mut self, generation: u32, slots: u32) -> RenderStep {
        let mut step = RenderStep::default();
        if let Some(next) = self.latest {
            if next.generation == generation {
                self.latest = None;
                if next.slot < slots {
                    if let Some(old) = self.current.filter(|c| *c != next) {
                        step.release.push(old);
                    }
                    self.current = Some(next);
                    step.upload = Some(next.slot);
                } else {
                    step.release.push(next);
                }
            }
        }
        step.draw = self
            .current
            .filter(|c| c.generation == generation && c.slot < slots)
            .map(|c| c.slot);
        step
    }

    /// New buffers replace the old ones: what was on screen is given back
    /// (the bridge ignores slots of an old generation).
    pub fn new_config(&mut self) -> Vec<SlotRef> {
        self.current.take().into_iter().collect()
    }

    /// The source is hidden: give everything back.
    pub fn hide(&mut self) -> Vec<SlotRef> {
        self.latest
            .take()
            .into_iter()
            .chain(self.current.take())
            .collect()
    }

    /// The connection ended: its slots are gone, nothing to give back.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The frame rate "same as OBS" stands for, from OBS's frame interval.
pub fn obs_fps(frame_interval_ns: u64) -> u32 {
    if frame_interval_ns == 0 {
        return 60;
    }
    let fps = (1_000_000_000 + frame_interval_ns / 2) / frame_interval_ns;
    u32::try_from(fps).unwrap_or(144).clamp(1, 144)
}

/// The draw flags of `gs_draw_sprite` for the two flip options.
pub fn flip_flags(horizontal: bool, vertical: bool) -> u32 {
    const GS_FLIP_U: u32 = 1 << 0;
    const GS_FLIP_V: u32 = 1 << 1;
    (if horizontal { GS_FLIP_U } else { 0 }) | (if vertical { GS_FLIP_V } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MirrorConfig {
        MirrorConfig {
            generation: 1,
            width: 1920,
            height: 1080,
            drm_fourcc: DRM_FORMAT_ABGR8888,
            modifier: 0,
            stride: 7680,
            offset: 0,
            size: 7680 * 1080,
            slots: 4,
            mode: MirrorMode::Shm,
            fps: 60,
        }
    }

    fn r(generation: u32, slot: u32) -> SlotRef {
        SlotRef { generation, slot }
    }

    #[test]
    fn accepts_the_bridge_layout_only() {
        assert!(valid_config(&config()));
        for bad in [
            MirrorConfig {
                slots: 0,
                ..config()
            },
            MirrorConfig {
                slots: 9,
                ..config()
            },
            MirrorConfig {
                width: 0,
                ..config()
            },
            MirrorConfig {
                height: 20_000,
                ..config()
            },
            MirrorConfig {
                stride: 7679,
                ..config()
            },
            MirrorConfig {
                size: 7680 * 1080 - 1,
                ..config()
            },
            MirrorConfig {
                offset: 4,
                ..config()
            },
            MirrorConfig {
                mode: MirrorMode::DmaBuf,
                ..config()
            },
            MirrorConfig {
                drm_fourcc: 0,
                ..config()
            },
            MirrorConfig {
                stride: u32::MAX,
                height: 16_384,
                ..config()
            },
        ] {
            assert!(!valid_config(&bad), "{bad:?}");
        }
    }

    #[test]
    fn shows_the_newest_and_gives_back_the_rest() {
        let mut q = FrameQueue::default();
        assert_eq!(q.render(1, 4), RenderStep::default());
        assert_eq!(q.on_frame(r(1, 0)), None);
        // A newer frame before the next render: slot 0 was never drawn.
        assert_eq!(q.on_frame(r(1, 1)), Some(r(1, 0)));
        let step = q.render(1, 4);
        assert_eq!(step.upload, Some(1));
        assert_eq!(step.draw, Some(1));
        assert!(step.release.is_empty());
        // Nothing new: keep drawing slot 1 without uploading.
        let step = q.render(1, 4);
        assert_eq!((step.upload, step.draw), (None, Some(1)));
        // Next frame replaces slot 1 on screen.
        q.on_frame(r(1, 2));
        let step = q.render(1, 4);
        assert_eq!(step.upload, Some(2));
        assert_eq!(step.release, vec![r(1, 1)]);
    }

    #[test]
    fn frames_of_other_generations_wait_or_go_back() {
        let mut q = FrameQueue::default();
        q.on_frame(r(2, 0));
        // Buffers of generation 2 not imported yet: wait.
        assert_eq!(q.render(1, 4), RenderStep::default());
        assert_eq!(q.render(2, 4).draw, Some(0));
        // Out-of-range slot: give it back.
        q.on_frame(r(2, 7));
        let step = q.render(2, 4);
        assert_eq!(step.release, vec![r(2, 7)]);
        assert_eq!(step.draw, Some(0));
    }

    #[test]
    fn hide_and_new_config_hand_everything_back() {
        let mut q = FrameQueue::default();
        q.on_frame(r(1, 0));
        q.render(1, 4);
        q.on_frame(r(1, 1));
        assert_eq!(q.hide(), vec![r(1, 1), r(1, 0)]);
        assert!(q.hide().is_empty());
        q.on_frame(r(1, 2));
        q.render(1, 4);
        assert_eq!(q.new_config(), vec![r(1, 2)]);
        assert_eq!(q.render(1, 4).draw, None);
    }

    #[test]
    fn same_slot_twice_is_not_released() {
        let mut q = FrameQueue::default();
        q.on_frame(r(1, 3));
        assert_eq!(q.on_frame(r(1, 3)), None);
        q.render(1, 4);
        q.on_frame(r(1, 3));
        assert!(q.render(1, 4).release.is_empty());
    }

    #[test]
    fn helpers() {
        assert_eq!(obs_fps(16_666_667), 60);
        assert_eq!(obs_fps(33_333_333), 30);
        assert_eq!(obs_fps(0), 60);
        assert_eq!(obs_fps(1), 144);
        assert_eq!(flip_flags(false, false), 0);
        assert_eq!(flip_flags(true, true), 3);
    }
}

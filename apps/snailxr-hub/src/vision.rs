//! Serene obsidian spatial backdrop for the pure visionOS desktop window (`Design::Vision`).
//! Emits zero floating blobs or water pools so the GPU shader draws only the calm studio room.

use crate::glyphs::Glyphs;
use crate::liquid::{Goal, Layout, Liquid, Words};
use crate::look::Look;
use crate::scene::Scene;

/// Zero-drop spatial backdrop for `Design::Vision`.
#[derive(Clone, Copy, Debug, Default)]
pub struct VisionBackdrop;

impl Liquid for VisionBackdrop {
    fn set(&mut self, _layout: Layout, _goal: Goal) {}

    fn step(&mut self, _dt: f32, _awake: bool) -> bool {
        false
    }

    fn drifting(&self) -> bool {
        false
    }

    fn time(&self) -> f32 {
        0.0
    }

    fn settle(&mut self) {}

    fn pour(&self, _scene: &mut Scene) {}

    fn write(
        &self,
        _scene: &mut Scene,
        _glyphs: &mut Glyphs,
        _look: &Look,
        _fonts: usize,
        _words: &Words,
    ) {
    }
}

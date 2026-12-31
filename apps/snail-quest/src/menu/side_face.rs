//! The atlas of the side drops' shared «Gota» layer ([`super::side`]) and the
//! thread that paints it: the «Streamers» pictures
//! ([`super::streamers_face::paint`]) on the left, the «Tracking» pictures on
//! the right. The thread repaints only when a content changes; the XR thread
//! never paints and never waits (`try_lock`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use snail_openxr_client::OverlayImage;
use snail_ui::{Appearance, Canvas, Fonts, Rect};

use super::streamers_face::{self, StreamersContent};
use super::tracking_face::{self, TrackingContent};

pub(crate) use super::streamers_face::BUBBLE_CONTENT;

/// Where one side's pictures sit in the atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SidePanelAtlas {
    /// The unfolded panel.
    pub panel: Rect,
    /// The folded drop's cell.
    pub bubble: Rect,
}

/// Width of the «Streamers» part of the atlas.
const STREAMERS_W: f32 = streamers_face::ATLAS_SIZE.0 as f32;
/// «Tracking» panel size in pixels (1280 px/m: 43.75 × 56.9 cm).
pub(crate) const TRACKING_PANEL_PX: (f32, f32) = (560.0, 728.0);

/// Atlas places, indexed by [`super::side::Side`].
pub(crate) const SIDE_PANELS: [SidePanelAtlas; 2] = [
    SidePanelAtlas {
        panel: Rect::new(
            0.0,
            0.0,
            streamers_face::PANEL_PX.0,
            streamers_face::PANEL_PX.1,
        ),
        bubble: streamers_face::BUBBLE_CELL,
    },
    SidePanelAtlas {
        panel: Rect::new(STREAMERS_W, 0.0, TRACKING_PANEL_PX.0, TRACKING_PANEL_PX.1),
        bubble: Rect::new(STREAMERS_W, TRACKING_PANEL_PX.1 + 4.0, 120.0, 120.0),
    },
];

/// The whole atlas.
pub(crate) const ATLAS_SIZE: (u32, u32) = (
    streamers_face::ATLAS_SIZE.0 + TRACKING_PANEL_PX.0 as u32,
    streamers_face::ATLAS_SIZE.1,
);

/// Everything one picture of the side layer shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SideContent {
    pub streamers: Option<StreamersContent>,
    pub tracking: Option<TrackingContent>,
}

/// The newest painted atlas.
#[derive(Clone)]
pub(crate) struct SideAtlas {
    pub image: Arc<OverlayImage>,
    pub appearance: Appearance,
}

/// Copies `part` into `atlas` with its top-left corner at `x`.
fn blit(atlas: &mut [u8], atlas_width: u32, part: &Canvas, x: u32) {
    let src = part.as_bytes();
    let row = part.width() as usize * 4;
    for y in 0..part.height().min(ATLAS_SIZE.1) as usize {
        let at = (y * atlas_width as usize + x as usize) * 4;
        atlas[at..at + row].copy_from_slice(&src[y * row..y * row + row]);
    }
}

/// Paints the whole atlas.
pub(crate) fn paint(fonts: &mut Fonts, appearance: Appearance, content: &SideContent) -> Vec<u8> {
    let mut rgba = vec![0_u8; ATLAS_SIZE.0 as usize * ATLAS_SIZE.1 as usize * 4];
    if let Some(streamers) = &content.streamers {
        let canvas = streamers_face::paint(fonts, appearance, streamers);
        blit(&mut rgba, ATLAS_SIZE.0, &canvas, 0);
    }
    if let Some(tracking) = &content.tracking {
        let canvas = tracking_face::paint(fonts, appearance, tracking);
        blit(&mut rgba, ATLAS_SIZE.0, &canvas, STREAMERS_W as u32);
    }
    rgba
}

struct State {
    atlas: Option<SideAtlas>,
    wanted: Option<(Appearance, SideContent)>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    revision: AtomicU64,
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Paints the side layer off the XR thread.
pub(crate) struct SideFaceThread {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    last_sent: Option<(Appearance, SideContent)>,
}

impl SideFaceThread {
    pub(crate) fn spawn() -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                atlas: None,
                wanted: None,
                shutdown: false,
            }),
            wake: Condvar::new(),
            revision: AtomicU64::new(0),
        });
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("snailxr-side".to_owned())
            .spawn(move || run(&thread_shared))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            last_sent: None,
        })
    }

    /// Asks for a picture of `content`; cheap when nothing changed.
    pub(crate) fn show(&mut self, appearance: Appearance, content: SideContent) {
        let wanted = Some((appearance, content));
        if self.last_sent == wanted {
            return;
        }
        // Never wait on the XR thread: retry next frame if the painter holds it.
        if let Ok(mut state) = self.shared.state.try_lock() {
            state.wanted = wanted;
            self.last_sent = wanted;
            self.shared.wake.notify_one();
        }
    }

    /// Newest atlas only if its revision is greater than `seen`.
    pub(crate) fn latest_since(&self, seen: u64) -> Option<SideAtlas> {
        if self.shared.revision.load(Ordering::Acquire) <= seen {
            return None;
        }
        self.shared.state.try_lock().ok()?.atlas.clone()
    }
}

impl Drop for SideFaceThread {
    fn drop(&mut self) {
        lock(&self.shared).shutdown = true;
        self.shared.wake.notify_one();
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                log::error!("SnailXR side drops thread panicked");
            }
        }
    }
}

fn run(shared: &Shared) {
    let mut fonts: Option<(Appearance, Fonts)> = None;
    let mut painted: Option<(Appearance, SideContent)> = None;
    let mut revision = 0_u64;
    loop {
        let wanted = {
            let mut state = lock(shared);
            loop {
                if state.shutdown {
                    return;
                }
                if state.wanted.is_some() && state.wanted != painted {
                    break state.wanted;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        let Some((appearance, content)) = wanted else {
            continue;
        };
        if fonts.as_ref().is_none_or(|(a, _)| *a != appearance) {
            match Fonts::with_set(appearance.font_category().set()) {
                Ok(next) => fonts = Some((appearance, next)),
                Err(error) => {
                    log::error!("SnailXR side drops disabled: fonts failed: {error}");
                    return;
                }
            }
        }
        let Some((_, fonts)) = fonts.as_mut() else {
            return;
        };
        let language = (content.tracking.as_ref().map(|content| content.language))
            .or(content.streamers.as_ref().map(|content| content.language));
        fonts.set_language(language.unwrap_or_default());
        let rgba = paint(fonts, appearance, &content);
        revision += 1;
        let image = Arc::new(OverlayImage {
            width: ATLAS_SIZE.0,
            height: ATLAS_SIZE.1,
            revision,
            rgba,
        });
        lock(shared).atlas = Some(SideAtlas { image, appearance });
        shared.revision.store(revision, Ordering::Release);
        painted = wanted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_do_not_overlap_and_fit_the_atlas() {
        let [streamers, tracking] = SIDE_PANELS;
        for region in [
            streamers.panel,
            streamers.bubble,
            tracking.panel,
            tracking.bubble,
        ] {
            assert!(region.x >= 0.0 && region.y >= 0.0);
            assert!(region.x + region.w <= ATLAS_SIZE.0 as f32);
            assert!(region.y + region.h <= ATLAS_SIZE.1 as f32);
        }
        assert!(streamers.panel.x + streamers.panel.w <= tracking.panel.x);
        assert!(ATLAS_SIZE.0 <= 2048 && ATLAS_SIZE.1 <= 2048);
    }

    #[test]
    fn streamers_pictures_land_at_the_left() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let content = SideContent {
            streamers: Some(StreamersContent::sample()),
            tracking: None,
        };
        let rgba = paint(&mut fonts, Appearance::Nacar, &content);
        let alpha = |x: u32, y: u32| rgba[((y * ATLAS_SIZE.0 + x) * 4 + 3) as usize];
        assert!(alpha(100, 100) > 0, "streamers panel painted");
        assert_eq!(alpha(ATLAS_SIZE.0 - 10, 100), 0, "tracking side empty");
    }

    #[test]
    fn tracking_pictures_land_at_the_right() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let content = SideContent {
            streamers: None,
            tracking: Some(TrackingContent::sample()),
        };
        let rgba = paint(&mut fonts, Appearance::Nacar, &content);
        let alpha = |x: u32, y: u32| rgba[((y * ATLAS_SIZE.0 + x) * 4 + 3) as usize];
        assert_eq!(alpha(100, 100), 0, "streamers side empty");
        assert!(
            alpha(STREAMERS_W as u32 + 100, 100) > 0,
            "tracking panel painted"
        );
        let cell = SIDE_PANELS[1].bubble;
        assert!(
            alpha(
                (cell.x + cell.w * 0.5) as u32,
                (cell.y + cell.h * 0.5) as u32
            ) > 0
        );
        assert_eq!(tracking_face::CANVAS_SIZE.1, ATLAS_SIZE.1);
    }
}

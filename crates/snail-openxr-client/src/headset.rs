//! What the client asks of the headset itself: its refresh rate and its
//! performance level. Both are requests the runtime answers later or not at
//! all, so the decisions live here where the PC tests reach them.

use std::time::{Duration, Instant};

/// How long a refresh change may go unconfirmed before it is asked again.
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// Requests per wanted rate, the first included.
const MAX_ATTEMPTS: u8 = 3;

/// Runtimes report 72.0 or 72.00001 alike.
fn same_rate(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    hz: f32,
    asked_at: Instant,
    attempts: u8,
}

/// The refresh rate asked for and not yet confirmed by
/// `DisplayRefreshRateChangedFB`.
#[derive(Debug, Default)]
pub(crate) struct RefreshRequest {
    pending: Option<Pending>,
}

impl RefreshRequest {
    /// Whether `rate` has to be requested from the runtime now.
    pub(crate) fn ask(&mut self, current: f32, rate: f32, now: Instant) -> bool {
        match self.pending {
            Some(pending) if same_rate(pending.hz, rate) => false,
            None if same_rate(current, rate) => false,
            _ => {
                self.pending = Some(Pending {
                    hz: rate,
                    asked_at: now,
                    attempts: 1,
                });
                true
            }
        }
    }

    /// The rate to request again, if the last request went unanswered.
    pub(crate) fn retry(&mut self, now: Instant) -> Option<f32> {
        let pending = self.pending.as_mut()?;
        if now.saturating_duration_since(pending.asked_at) < RETRY_AFTER {
            return None;
        }
        if pending.attempts >= MAX_ATTEMPTS {
            self.pending = None;
            return None;
        }
        pending.attempts += 1;
        pending.asked_at = now;
        Some(pending.hz)
    }

    /// The runtime reports that the display now runs at `hz`.
    pub(crate) fn changed(&mut self, hz: f32) {
        if self
            .pending
            .is_some_and(|pending| same_rate(pending.hz, hz))
        {
            self.pending = None;
        }
    }
}

/// `XR_EXT_performance_settings` level asked for, for CPU and GPU alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PerformanceLevel {
    SustainedLow,
    SustainedHigh,
}

/// The level wanted now. Nothing is asked for before the first stream or
/// sleep, so an app that only shows its lobby keeps the runtime's default.
pub(crate) fn performance_level(
    resting: bool,
    streaming: bool,
    applied: Option<PerformanceLevel>,
) -> Option<PerformanceLevel> {
    if resting {
        Some(PerformanceLevel::SustainedLow)
    } else if streaming || applied.is_some() {
        Some(PerformanceLevel::SustainedHigh)
    } else {
        None
    }
}

/// What a projection swapchain image shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProjectionPicture {
    /// Revision of the PC's frame; `None` is the plain backdrop.
    pub revision: Option<u64>,
}

/// Whether the image released last can be shown again instead of drawing
/// `wanted`. Only while resting: the compositor turns it with the head, and a
/// game held at a few frames per second repeats most of them. `None` is a
/// picture that is different in every frame.
pub(crate) fn projection_reusable(
    resting: bool,
    released: Option<ProjectionPicture>,
    wanted: Option<ProjectionPicture>,
) -> bool {
    resting && wanted.is_some() && released == wanted
}

/// When the monitor's swapchain may be shown. The application learns that the
/// decoder rendered a picture a moment before (or after) that picture is drawn,
/// and must not show the one left from the last time the monitor was open.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PictureGate {
    drawn: bool,
    /// The swapchain holds a picture drawn for the present opening.
    fresh: bool,
    /// Last change, and what it changed to.
    changed: Option<(std::time::Instant, bool)>,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl PictureGate {
    /// Pictures of a closed monitor stop coming within this time. A new one
    /// that has not come by then is not coming: the monitor is still.
    const SETTLE: std::time::Duration = std::time::Duration::from_millis(100);

    pub(crate) fn set_visible(&mut self, now: std::time::Instant, visible: bool) {
        if self.changed.is_some_and(|(_, was)| was == visible)
            || (self.changed.is_none() && !visible)
        {
            return;
        }
        self.changed = Some((now, visible));
        if !visible {
            self.fresh = false;
        }
    }

    /// A picture was drawn into the swapchain.
    pub(crate) fn drawn(&mut self, now: std::time::Instant) {
        self.drawn = true;
        self.fresh |= match self.changed {
            Some((since, false)) => now.saturating_duration_since(since) >= Self::SETTLE,
            _ => true,
        };
    }

    pub(crate) fn shows(&self, now: std::time::Instant) -> bool {
        let Some((since, true)) = self.changed else {
            return false;
        };
        self.drawn && (self.fresh || now.saturating_duration_since(since) >= Self::SETTLE)
    }
}

/// Eye size that keeps the densest part of a foveated eye: its centre holds
/// `2 − edge_ratio` times the pixels of a linear image of the same size.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn linear_eye_size(
    eye: (u32, u32),
    foveation: Option<snail_core::FoveationParams>,
) -> (u32, u32) {
    let Some(foveation) = foveation else {
        return eye;
    };
    let grow = |size: u32, ratio: f32| {
        let gain = (2.0 - ratio).clamp(1.0, 2.0);
        // Even, like every encoded size.
        ((size as f32 * gain / 2.0).round() as u32).saturating_mul(2)
    };
    (
        grow(eye.0, foveation.edge_ratio[0]),
        grow(eye.1, foveation.edge_ratio[1]),
    )
}

/// Size of each eye of the projection swapchain: that of the stream when
/// `stream_sized` and one is arriving, the recommended one otherwise; never
/// past what the runtime takes.
pub(crate) fn projection_size(
    stream_eye: Option<(u32, u32)>,
    stream_sized: bool,
    recommended: (u32, u32),
    max: (u32, u32),
) -> (u32, u32) {
    match stream_eye {
        Some((width, height)) if stream_sized && width > 0 && height > 0 => {
            (width.min(max.0.max(1)), height.min(max.1.max(1)))
        }
        _ => recommended,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resting_headset_draws_each_picture_once() {
        let picture = |revision| Some(ProjectionPicture { revision });
        let seven = picture(Some(7));
        assert!(projection_reusable(true, seven, seven));
        assert!(!projection_reusable(false, seven, seven), "awake");
        assert!(!projection_reusable(true, seven, picture(Some(8))));
        assert!(!projection_reusable(true, None, seven), "a new swapchain");
        assert!(!projection_reusable(true, None, None), "always different");
        assert!(projection_reusable(true, picture(None), picture(None)));
    }

    #[test]
    fn the_monitor_never_reopens_on_an_old_picture() {
        let start = std::time::Instant::now();
        let at = |ms| start + std::time::Duration::from_millis(ms);
        let mut gate = PictureGate::default();
        gate.set_visible(at(0), false);
        gate.set_visible(at(5), true);
        assert!(!gate.shows(at(500)), "nothing was drawn yet");
        gate.drawn(at(500));
        assert!(gate.shows(at(500)));

        // Closed: a late picture of that opening does not count as new.
        gate.set_visible(at(1_000), false);
        gate.drawn(at(1_010));
        assert!(!gate.shows(at(1_010)));
        gate.set_visible(at(5_000), true);
        assert!(!gate.shows(at(5_000)));
        gate.drawn(at(5_011));
        assert!(gate.shows(at(5_011)));

        // The picture may also be drawn just before the opening is known.
        gate.set_visible(at(6_000), false);
        gate.drawn(at(9_000));
        gate.set_visible(at(9_010), true);
        assert!(gate.shows(at(9_010)));

        // A quick reopening over a still desktop: what there is, is current.
        gate.set_visible(at(10_000), false);
        gate.drawn(at(10_050));
        gate.set_visible(at(10_060), true);
        assert!(!gate.shows(at(10_060)));
        assert!(gate.shows(at(10_160)));
    }

    #[test]
    fn a_foveated_eye_needs_the_density_of_its_centre() {
        assert_eq!(linear_eye_size((1_000, 1_200), None), (1_000, 1_200));
        let foveation = snail_core::FoveationParams {
            center_left: [0.5; 2],
            center_right: [0.5; 2],
            edge_ratio: [0.5, 0.75],
        };
        assert_eq!(
            linear_eye_size((1_000, 1_200), Some(foveation)),
            (1_500, 1_500)
        );
    }

    #[test]
    fn a_change_is_asked_once_and_retried_a_bounded_number_of_times() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut request = RefreshRequest::default();
        assert!(!request.ask(72.0, 72.0, at(0)), "already there");
        assert!(request.ask(72.0, 90.0, at(0)));
        assert!(!request.ask(72.0, 90.0, at(1)), "in flight");
        assert_eq!(request.retry(at(1)), None, "too early");
        assert_eq!(request.retry(at(2)), Some(90.0));
        assert_eq!(request.retry(at(4)), Some(90.0));
        assert_eq!(request.retry(at(6)), None, "gives up");
        assert!(request.ask(72.0, 90.0, at(7)), "may be asked anew");
    }

    #[test]
    fn only_the_confirmation_of_the_wanted_rate_ends_the_wait() {
        let now = Instant::now();
        let later = now + RETRY_AFTER;
        let mut request = RefreshRequest::default();
        assert!(request.ask(72.0, 90.0, now));
        request.changed(80.0);
        assert_eq!(request.retry(later), Some(90.0));
        request.changed(90.0001);
        assert_eq!(request.retry(later + RETRY_AFTER), None);
    }

    #[test]
    fn going_back_before_the_confirmation_is_still_sent() {
        let now = Instant::now();
        let mut request = RefreshRequest::default();
        assert!(request.ask(72.0, 90.0, now));
        assert!(request.ask(72.0, 72.0, now));
    }

    #[test]
    fn performance_follows_streaming_and_sleep() {
        use PerformanceLevel::{SustainedHigh, SustainedLow};
        assert_eq!(performance_level(false, false, None), None);
        assert_eq!(performance_level(false, true, None), Some(SustainedHigh));
        assert_eq!(performance_level(true, true, None), Some(SustainedLow));
        assert_eq!(
            performance_level(false, false, Some(SustainedLow)),
            Some(SustainedHigh)
        );
    }

    #[test]
    fn the_projection_follows_the_stream_only_when_asked() {
        let recommended = (1680, 1760);
        let max = (4096, 4096);
        let eye = Some((2064, 2208));
        assert_eq!(projection_size(eye, false, recommended, max), recommended);
        assert_eq!(projection_size(None, true, recommended, max), recommended);
        assert_eq!(projection_size(eye, true, recommended, max), (2064, 2208));
        assert_eq!(
            projection_size(eye, true, recommended, (2000, 4096)),
            (2000, 2208)
        );
        assert_eq!(
            projection_size(Some((0, 0)), true, recommended, max),
            recommended
        );
    }
}

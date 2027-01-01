//! The body tracker of whichever runtime this is.

use openxr as xr;
use snail_core::{MetaBodyRequest, MetaBodySkeletonSnapshot};

use crate::body_meta::device::{LocatedBody, MetaBodyTracker};
use crate::body_meta::MetaBodyActions;
use crate::body_pico::device::PicoBodyTracker;
use crate::body_source::BodyTrackingSource;

/// What the instance was created with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BodyExtensions {
    pub(crate) source: Option<BodyTrackingSource>,
    /// `XR_META_body_tracking_fidelity`.
    pub(crate) fidelity: bool,
    /// `XR_BD_body_tracking_auxiliary_metrics`.
    pub(crate) metrics: bool,
}

impl BodyExtensions {
    /// `request` as this runtime can serve it.
    pub(crate) fn request(&self, request: MetaBodyRequest) -> MetaBodyRequest {
        match self.source {
            Some(BodyTrackingSource::Pico) => crate::body_pico::request(request),
            _ => request,
        }
    }
}

pub(crate) enum BodyTracker {
    Meta(MetaBodyTracker),
    Pico(Box<PicoBodyTracker>),
}

impl BodyTracker {
    pub(crate) fn create<G>(
        extensions: BodyExtensions,
        instance: &xr::Instance,
        system: xr::SystemId,
        session: &xr::Session<G>,
    ) -> Result<Self, String> {
        match extensions.source {
            Some(BodyTrackingSource::Meta) => {
                MetaBodyTracker::create(instance, session, extensions.fidelity).map(Self::Meta)
            }
            Some(BodyTrackingSource::Pico) => {
                PicoBodyTracker::create(instance, system, session, extensions.metrics)
                    .map(|tracker| Self::Pico(Box::new(tracker)))
            }
            None => Err("the runtime has no body tracking".into()),
        }
    }

    /// Everything in `actions` but creating and destroying.
    pub(crate) fn apply(&self, actions: MetaBodyActions) {
        match self {
            Self::Meta(tracker) => {
                if let Some(high) = actions.request_fidelity {
                    tracker.request_fidelity(high);
                }
                if actions.reset_calibration {
                    tracker.reset_calibration();
                }
                if let Some(height_cm) = actions.suggest_height_cm {
                    tracker.suggest_height(height_cm);
                }
            }
            Self::Pico(tracker) => {
                if actions.reset_calibration {
                    tracker.open_calibration();
                }
            }
        }
    }

    /// Joints at `time` in `space`; `None` if the call fails.
    pub(crate) fn locate(&mut self, space: &xr::Space, time: xr::Time) -> Option<LocatedBody> {
        match self {
            Self::Meta(tracker) => tracker.locate(space, time),
            Self::Pico(tracker) => tracker.locate(space, time),
        }
    }

    /// The rest pose, or `None` if there is none.
    pub(crate) fn skeleton(&mut self, changed_count: u32) -> Option<MetaBodySkeletonSnapshot> {
        match self {
            Self::Meta(tracker) => tracker.skeleton(changed_count),
            Self::Pico(tracker) => tracker.skeleton(),
        }
    }
}

//! Who tracks the body on this headset.

/// The body tracking of the OpenXR runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyTrackingSource {
    /// `XR_FB_body_tracking` with the full-body joints of Meta.
    Meta,
    /// `XR_BD_body_tracking`, from the PICO Motion Trackers.
    Pico,
}

impl BodyTrackingSource {
    /// From whether the runtime has the extensions of each one.
    #[cfg(any(target_os = "android", test))]
    pub(crate) const fn choose(meta: bool, pico: bool) -> Option<Self> {
        match (meta, pico) {
            (true, _) => Some(Self::Meta),
            (false, true) => Some(Self::Pico),
            (false, false) => None,
        }
    }
}

//! Meta body tracking on the headset (`XR_FB_body_tracking` with the
//! full-body joint set of `XR_META_body_tracking_full_body`, plus fidelity and
//! calibration when the runtime has them).
//!
//! The tracker only runs while the app asks for it ([`MetaBodyRequest`]):
//! with another body source active nothing is created and the cameras stay
//! free. The joints are located at the head pose time, in the same reference
//! space as the controllers, and only the 17 the PC needs leave this module.
//!
//! Everything that is not an OpenXR call lives above the `device` module so
//! it is tested on the PC.

use snail_core::{
    MetaBodyJoint, MetaBodyJointSample, MetaBodyRequest, BODY_JOINT_KNOWN_FLAGS,
    BODY_JOINT_ORIENTATION_TRACKED, BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED,
    BODY_JOINT_POSITION_VALID, META_BODY_JOINT_COUNT,
};

/// Length of the location array of a `FULL_BODY_META` tracker
/// (`XR_FULL_BODY_JOINT_COUNT_META`).
pub(crate) const FULL_BODY_JOINT_COUNT: usize = 84;

/// What to do with the tracker this frame, in this order: destroy or create,
/// fidelity, reset, height.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MetaBodyActions {
    pub(crate) destroy: bool,
    pub(crate) create: bool,
    /// `Some(true)` asks for high fidelity, `Some(false)` for low.
    pub(crate) request_fidelity: Option<bool>,
    /// `xrResetBodyTrackingCalibrationMETA`: drops a suggested height and
    /// lets the runtime calibrate again.
    pub(crate) reset_calibration: bool,
    /// `xrSuggestBodyTrackingCalibrationOverrideMETA` with this height.
    pub(crate) suggest_height_cm: Option<u16>,
}

/// Turns the request read every frame into tracker actions, applying each
/// change once.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MetaBodyControl {
    running: bool,
    /// Creation failed for this request; retried only after the request is
    /// switched off and on again (a missing permission does not fix itself
    /// within a session).
    failed: bool,
    fidelity: Option<bool>,
    height_cm: Option<u16>,
    reset_serial: u32,
}

impl MetaBodyControl {
    /// `available`: the runtime has the extensions.
    pub(crate) fn plan(&mut self, request: MetaBodyRequest, available: bool) -> MetaBodyActions {
        let mut actions = MetaBodyActions::default();
        if !request.enabled || !available {
            self.failed = false;
            if self.running {
                self.running = false;
                actions.destroy = true;
            }
            return actions;
        }
        if !self.running {
            if self.failed {
                return actions;
            }
            self.running = true;
            self.fidelity = None;
            self.height_cm = None;
            // A reset asked for before the tracker existed has nothing to reset.
            self.reset_serial = request.reset_serial;
            actions.create = true;
        }
        if self.fidelity != Some(request.high_fidelity) {
            self.fidelity = Some(request.high_fidelity);
            actions.request_fidelity = Some(request.high_fidelity);
        }
        if self.reset_serial != request.reset_serial {
            self.reset_serial = request.reset_serial;
            actions.reset_calibration = true;
            // The reset also dropped the suggested height: suggest it again.
            if self.height_cm.is_some_and(|cm| cm > 0) {
                self.height_cm = None;
            }
        }
        if self.height_cm != Some(request.height_cm) {
            let previous = self.height_cm.replace(request.height_cm);
            if request.height_cm > 0 {
                actions.suggest_height_cm = Some(request.height_cm);
            } else if previous.is_some_and(|cm| cm > 0) {
                // Back to the runtime's own estimate.
                actions.reset_calibration = true;
            }
        }
        actions
    }

    /// The tracker could not be created.
    pub(crate) fn creation_failed(&mut self) {
        self.running = false;
        self.failed = true;
    }

    #[cfg(test)]
    pub(crate) const fn running(&self) -> bool {
        self.running
    }
}

/// Sends the rest skeleton once per `skeleton_changed_count`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SkeletonWatch {
    sent: Option<u32>,
}

impl SkeletonWatch {
    /// Whether the skeleton for `count` still has to be read.
    pub(crate) fn due(&self, active: bool, count: u32) -> bool {
        active && self.sent != Some(count)
    }

    pub(crate) fn sent(&mut self, count: u32) {
        self.sent = Some(count);
    }

    /// The tracker was destroyed: a new one starts over.
    pub(crate) fn reset(&mut self) {
        self.sent = None;
    }
}

/// One joint as the runtime located it: its `XrSpaceLocationFlags`, position
/// and `[x, y, z, w]` orientation. Invalid or non-finite parts are dropped
/// with their flags.
pub(crate) fn joint_sample(
    location_flags: u64,
    position: [f32; 3],
    orientation: [f32; 4],
) -> MetaBodyJointSample {
    // `XrSpaceLocationFlags` and `BODY_JOINT_*` share bits 0..4.
    let mut flags = (location_flags & u64::from(BODY_JOINT_KNOWN_FLAGS)) as u8;
    let mut sample = MetaBodyJointSample::MISSING;
    if flags & BODY_JOINT_POSITION_VALID != 0 && position.iter().all(|c| c.is_finite()) {
        sample.position = position;
    } else {
        flags &= !(BODY_JOINT_POSITION_VALID | BODY_JOINT_POSITION_TRACKED);
    }
    match normalized(orientation).filter(|_| flags & BODY_JOINT_ORIENTATION_VALID != 0) {
        Some(q) => sample.orientation = q,
        None => flags &= !(BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_ORIENTATION_TRACKED),
    }
    sample.flags = flags;
    sample
}

/// The 17 joints the PC needs out of the full-body location array.
/// `location(i)` gives joint `i` of the OpenXR array as for [`joint_sample`].
pub(crate) fn pick_joints(
    location: impl Fn(usize) -> (u64, [f32; 3], [f32; 4]),
) -> [MetaBodyJointSample; META_BODY_JOINT_COUNT] {
    MetaBodyJoint::ALL.map(|joint| {
        let (flags, position, orientation) = location(joint.openxr_index());
        joint_sample(flags, position, orientation)
    })
}

/// `XrBodyJointLocationsFB::confidence` clamped to `0.0..=1.0`; `0.0` when
/// not a number.
pub(crate) fn confidence(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn normalized(q: [f32; 4]) -> Option<[f32; 4]> {
    if !q.iter().all(|c| c.is_finite()) {
        return None;
    }
    let norm = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    (norm > 1e-6).then(|| q.map(|c| c / norm))
}

#[cfg(target_os = "android")]
pub(crate) mod device {
    //! The OpenXR calls. Function tables come from the `openxr` crate except
    //! fidelity, which `openxr-sys` 0.13 does not know: it is declared here
    //! from the Khronos `openxr.h`.

    use std::ffi::{c_void, CStr};
    use std::ptr;
    use std::time::{Duration, Instant};

    use openxr as xr;
    use openxr::sys;
    use openxr::sys::Handle as _;
    use snail_core::{
        MetaBodyCalibration, MetaBodyFidelity, MetaBodyJoint, MetaBodyJointSample,
        MetaBodySkeletonSnapshot, META_BODY_JOINT_COUNT,
    };

    use super::{confidence, pick_joints, FULL_BODY_JOINT_COUNT};

    /// `XR_META_body_tracking_fidelity`, NUL-terminated like the names in
    /// `xr::ExtensionSet::other`.
    pub(crate) const FIDELITY_EXTENSION: &[u8] = b"XR_META_body_tracking_fidelity\0";
    const FIDELITY_FUNCTION: &CStr = c"xrRequestBodyTrackingFidelityMETA";
    /// `XR_TYPE_BODY_TRACKING_FIDELITY_STATUS_META`.
    const TYPE_FIDELITY_STATUS: i32 = 1_000_284_000;
    /// `XR_BODY_TRACKING_FIDELITY_LOW_META` / `_HIGH_META`.
    const FIDELITY_LOW: i32 = 1;
    const FIDELITY_HIGH: i32 = 2;

    /// `XrBodyTrackingFidelityStatusMETA`.
    #[repr(C)]
    struct FidelityStatus {
        ty: sys::StructureType,
        next: *mut c_void,
        fidelity: i32,
    }

    /// `PFN_xrRequestBodyTrackingFidelityMETA`.
    type RequestFidelity = unsafe extern "system" fn(sys::BodyTrackerFB, i32) -> sys::Result;

    /// One located body.
    pub(crate) struct LocatedBody {
        pub(crate) active: bool,
        pub(crate) confidence: f32,
        pub(crate) skeleton_changed_count: u32,
        pub(crate) fidelity: MetaBodyFidelity,
        pub(crate) calibration: MetaBodyCalibration,
        pub(crate) joints: [MetaBodyJointSample; META_BODY_JOINT_COUNT],
    }

    /// What the PC gets while Meta gives no body.
    pub(crate) const NO_BODY: LocatedBody = LocatedBody {
        active: false,
        confidence: 0.0,
        skeleton_changed_count: 0,
        fidelity: MetaBodyFidelity::Unknown,
        calibration: MetaBodyCalibration::Unknown,
        joints: [MetaBodyJointSample::MISSING; META_BODY_JOINT_COUNT],
    };

    /// An `XrBodyTrackerFB` with the `FULL_BODY_META` joint set, destroyed on
    /// drop.
    pub(crate) struct MetaBodyTracker {
        tracker: sys::BodyTrackerFB,
        body: xr::raw::BodyTrackingFB,
        calibration: Option<xr::raw::BodyTrackingCalibrationMETA>,
        request_fidelity: Option<RequestFidelity>,
        locations: Vec<sys::BodyJointLocationFB>,
        skeleton: Vec<sys::BodySkeletonJointFB>,
        cost: LocateCost,
    }

    /// CPU time of the locate function, logged every [`LocateCost::EVERY`]
    /// calls.
    pub(crate) struct LocateCost {
        function: &'static str,
        calls: u32,
        failures: u32,
        total: Duration,
        max: Duration,
    }

    impl LocateCost {
        const EVERY: u32 = 1_000;

        pub(crate) const fn new(function: &'static str) -> Self {
            Self {
                function,
                calls: 0,
                failures: 0,
                total: Duration::ZERO,
                max: Duration::ZERO,
            }
        }

        pub(crate) fn add(&mut self, elapsed: Duration, result: sys::Result) {
            self.calls += 1;
            self.total += elapsed;
            self.max = self.max.max(elapsed);
            if result != sys::Result::SUCCESS {
                if self.failures == 0 {
                    log::warn!("{} returned {result:?}", self.function);
                }
                self.failures += 1;
            }
            if self.calls == Self::EVERY {
                log::info!(
                    "{}: {} calls, {} failed, mean {} us, max {} us",
                    self.function,
                    self.calls,
                    self.failures,
                    (self.total / self.calls).as_micros(),
                    self.max.as_micros()
                );
                *self = Self::new(self.function);
            }
        }
    }

    impl MetaBodyTracker {
        /// `fidelity_enabled`: the fidelity extension was enabled with
        /// `instance`.
        pub(crate) fn create<G>(
            instance: &xr::Instance,
            session: &xr::Session<G>,
            fidelity_enabled: bool,
        ) -> Result<Self, String> {
            let exts = instance.exts();
            let body = exts
                .fb_body_tracking
                .ok_or("XR_FB_body_tracking is not enabled")?;
            if exts.meta_body_tracking_full_body.is_none() {
                return Err("XR_META_body_tracking_full_body is not enabled".into());
            }
            let request_fidelity = if fidelity_enabled {
                let mut function = None;
                // SAFETY: valid instance and NUL-terminated name; `function`
                // is writable for the call.
                let result = unsafe {
                    (instance.entry().fp().get_instance_proc_addr)(
                        instance.as_raw(),
                        FIDELITY_FUNCTION.as_ptr(),
                        &mut function,
                    )
                };
                match function.filter(|_| result == sys::Result::SUCCESS) {
                    // SAFETY: the runtime returned the pointer for this name,
                    // whose signature is `PFN_xrRequestBodyTrackingFidelityMETA`.
                    Some(function) => Some(unsafe {
                        std::mem::transmute::<unsafe extern "system" fn(), RequestFidelity>(
                            function,
                        )
                    }),
                    None => {
                        log::warn!("Meta body fidelity: no {FIDELITY_FUNCTION:?} ({result:?})");
                        None
                    }
                }
            } else {
                None
            };
            let info = sys::BodyTrackerCreateInfoFB {
                ty: sys::BodyTrackerCreateInfoFB::TYPE,
                next: ptr::null(),
                body_joint_set: sys::BodyJointSetFB::FULL_BODY_M,
            };
            let mut tracker = sys::BodyTrackerFB::NULL;
            // SAFETY: the extension is enabled; `info` and `tracker` outlive
            // the call.
            let result =
                unsafe { (body.create_body_tracker)(session.as_raw(), &info, &mut tracker) };
            if result != sys::Result::SUCCESS {
                return Err(format!("xrCreateBodyTrackerFB returned {result:?}"));
            }
            let zero_pose = sys::Posef {
                orientation: sys::Quaternionf {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    w: 1.0,
                },
                position: sys::Vector3f::default(),
            };
            Ok(Self {
                tracker,
                body,
                calibration: exts.meta_body_tracking_calibration,
                request_fidelity,
                locations: vec![
                    sys::BodyJointLocationFB {
                        location_flags: sys::SpaceLocationFlags::EMPTY,
                        pose: zero_pose,
                    };
                    FULL_BODY_JOINT_COUNT
                ],
                skeleton: vec![
                    sys::BodySkeletonJointFB {
                        joint: 0,
                        parent_joint: 0,
                        pose: zero_pose,
                    };
                    FULL_BODY_JOINT_COUNT
                ],
                cost: LocateCost::new("xrLocateBodyJointsFB"),
            })
        }

        pub(crate) fn request_fidelity(&self, high: bool) {
            let Some(request) = self.request_fidelity else {
                return;
            };
            let fidelity = if high { FIDELITY_HIGH } else { FIDELITY_LOW };
            // SAFETY: live tracker; the function belongs to the enabled
            // fidelity extension.
            let result = unsafe { request(self.tracker, fidelity) };
            log::info!("Meta body fidelity high={high}: {result:?}");
        }

        pub(crate) fn suggest_height(&self, height_cm: u16) {
            let Some(calibration) = self.calibration else {
                log::warn!("Meta body calibration unavailable on this headset");
                return;
            };
            let info = sys::BodyTrackingCalibrationInfoMETA {
                ty: sys::BodyTrackingCalibrationInfoMETA::TYPE,
                next: ptr::null(),
                body_height: f32::from(height_cm) / 100.0,
            };
            // SAFETY: live tracker; `info` outlives the call.
            let result = unsafe {
                (calibration.suggest_body_tracking_calibration_override)(self.tracker, &info)
            };
            log::info!("Meta body height {height_cm} cm suggested: {result:?}");
        }

        pub(crate) fn reset_calibration(&self) {
            let Some(calibration) = self.calibration else {
                log::warn!("Meta body calibration unavailable on this headset");
                return;
            };
            // SAFETY: live tracker.
            let result = unsafe { (calibration.reset_body_tracking_calibration)(self.tracker) };
            log::info!("Meta body calibration reset: {result:?}");
        }

        /// Joints at `time` in `space`; `None` if the call fails.
        pub(crate) fn locate(&mut self, space: &xr::Space, time: xr::Time) -> Option<LocatedBody> {
            let mut fidelity = FidelityStatus {
                ty: sys::StructureType::from_raw(TYPE_FIDELITY_STATUS),
                next: ptr::null_mut(),
                fidelity: 0,
            };
            let mut calibration = sys::BodyTrackingCalibrationStatusMETA {
                ty: sys::BodyTrackingCalibrationStatusMETA::TYPE,
                next: ptr::null_mut(),
                status: sys::BodyTrackingCalibrationStateMETA::from_raw(0),
            };
            // Chain only the structures of enabled extensions.
            let mut next: *mut c_void = ptr::null_mut();
            if self.request_fidelity.is_some() {
                next = ptr::addr_of_mut!(fidelity).cast();
            }
            if self.calibration.is_some() {
                calibration.next = next;
                next = ptr::addr_of_mut!(calibration).cast();
            }
            let mut locations = sys::BodyJointLocationsFB {
                ty: sys::BodyJointLocationsFB::TYPE,
                next,
                is_active: sys::FALSE,
                confidence: 0.0,
                joint_count: FULL_BODY_JOINT_COUNT as u32,
                joint_locations: self.locations.as_mut_ptr(),
                skeleton_changed_count: 0,
                time: sys::Time::from_nanos(0),
            };
            let info = sys::BodyJointsLocateInfoFB {
                ty: sys::BodyJointsLocateInfoFB::TYPE,
                next: ptr::null(),
                base_space: space.as_raw(),
                time,
            };
            let started = Instant::now();
            // SAFETY: live tracker and space; every chained structure and the
            // `FULL_BODY_JOINT_COUNT` location array outlive the call.
            let result =
                unsafe { (self.body.locate_body_joints)(self.tracker, &info, &mut locations) };
            self.cost.add(started.elapsed(), result);
            if result != sys::Result::SUCCESS {
                return None;
            }
            let active = locations.is_active != sys::FALSE;
            let joints = if active {
                let source = &self.locations;
                pick_joints(|index| {
                    let joint = &source[index];
                    let p = joint.pose.position;
                    let q = joint.pose.orientation;
                    (
                        joint.location_flags.into_raw(),
                        [p.x, p.y, p.z],
                        [q.x, q.y, q.z, q.w],
                    )
                })
            } else {
                [MetaBodyJointSample::MISSING; META_BODY_JOINT_COUNT]
            };
            Some(LocatedBody {
                active,
                confidence: confidence(locations.confidence),
                skeleton_changed_count: locations.skeleton_changed_count,
                fidelity: match (self.request_fidelity, fidelity.fidelity) {
                    (Some(_), FIDELITY_HIGH) => MetaBodyFidelity::High,
                    (Some(_), FIDELITY_LOW) => MetaBodyFidelity::Low,
                    _ => MetaBodyFidelity::Unknown,
                },
                calibration: match (self.calibration, calibration.status) {
                    (Some(_), sys::BodyTrackingCalibrationStateMETA::VALID) => {
                        MetaBodyCalibration::Valid
                    }
                    (Some(_), sys::BodyTrackingCalibrationStateMETA::CALIBRATING) => {
                        MetaBodyCalibration::Calibrating
                    }
                    (Some(_), sys::BodyTrackingCalibrationStateMETA::INVALID) => {
                        MetaBodyCalibration::Invalid
                    }
                    _ => MetaBodyCalibration::Unknown,
                },
                joints,
            })
        }

        /// The rest skeleton, or `None` if the call fails.
        pub(crate) fn skeleton(
            &mut self,
            skeleton_changed_count: u32,
        ) -> Option<MetaBodySkeletonSnapshot> {
            let mut skeleton = sys::BodySkeletonFB {
                ty: sys::BodySkeletonFB::TYPE,
                next: ptr::null_mut(),
                joint_count: FULL_BODY_JOINT_COUNT as u32,
                joints: self.skeleton.as_mut_ptr(),
            };
            // SAFETY: live tracker; the `FULL_BODY_JOINT_COUNT` array outlives
            // the call.
            let result = unsafe { (self.body.get_body_skeleton)(self.tracker, &mut skeleton) };
            if result != sys::Result::SUCCESS {
                log::warn!("xrGetBodySkeletonFB returned {result:?}");
                return None;
            }
            let joints = MetaBodyJoint::ALL.map(|joint| {
                let pose = self.skeleton[joint.openxr_index()].pose;
                (
                    [pose.position.x, pose.position.y, pose.position.z],
                    [
                        pose.orientation.x,
                        pose.orientation.y,
                        pose.orientation.z,
                        pose.orientation.w,
                    ],
                )
            });
            Some(MetaBodySkeletonSnapshot {
                skeleton_changed_count,
                joints,
            })
        }
    }

    impl Drop for MetaBodyTracker {
        fn drop(&mut self) {
            // SAFETY: created by `create` and destroyed only here.
            let result = unsafe { (self.body.destroy_body_tracker)(self.tracker) };
            if result != sys::Result::SUCCESS {
                log::warn!("xrDestroyBodyTrackerFB returned {result:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(enabled: bool) -> MetaBodyRequest {
        MetaBodyRequest {
            enabled,
            high_fidelity: true,
            height_cm: 0,
            reset_serial: 0,
        }
    }

    #[test]
    fn indices_match_openxr_sys() {
        use openxr_sys::FullBodyJointMETA as J;
        let expected = [
            J::HIPS,
            J::SPINE_MIDDLE,
            J::CHEST,
            J::NECK,
            J::HEAD,
            J::LEFT_ARM_UPPER,
            J::LEFT_ARM_LOWER,
            J::RIGHT_ARM_UPPER,
            J::RIGHT_ARM_LOWER,
            J::LEFT_UPPER_LEG,
            J::LEFT_LOWER_LEG,
            J::LEFT_FOOT_ANKLE,
            J::LEFT_FOOT_BALL,
            J::RIGHT_UPPER_LEG,
            J::RIGHT_LOWER_LEG,
            J::RIGHT_FOOT_ANKLE,
            J::RIGHT_FOOT_BALL,
        ];
        for (joint, openxr) in MetaBodyJoint::ALL.iter().zip(expected) {
            assert_eq!(
                joint.openxr_index(),
                openxr.into_raw() as usize,
                "{joint:?}"
            );
        }
        assert_eq!(FULL_BODY_JOINT_COUNT, J::COUNT.into_raw() as usize);
        assert_eq!(
            u64::from(BODY_JOINT_KNOWN_FLAGS),
            openxr_sys::SpaceLocationFlags::ORIENTATION_VALID.into_raw()
                | openxr_sys::SpaceLocationFlags::POSITION_VALID.into_raw()
                | openxr_sys::SpaceLocationFlags::ORIENTATION_TRACKED.into_raw()
                | openxr_sys::SpaceLocationFlags::POSITION_TRACKED.into_raw()
        );
    }

    #[test]
    fn nothing_runs_while_another_source_is_active() {
        let mut control = MetaBodyControl::default();
        assert_eq!(
            control.plan(request(false), true),
            MetaBodyActions::default()
        );
        assert_eq!(
            control.plan(request(true), false),
            MetaBodyActions::default()
        );
        assert!(!control.running());
    }

    #[test]
    fn the_tracker_is_created_once_and_destroyed_when_switched_off() {
        let mut control = MetaBodyControl::default();
        let first = control.plan(request(true), true);
        assert!(first.create);
        assert_eq!(first.request_fidelity, Some(true));
        assert_eq!(first.suggest_height_cm, None);
        assert!(!first.reset_calibration);
        assert_eq!(
            control.plan(request(true), true),
            MetaBodyActions::default()
        );
        let off = control.plan(request(false), true);
        assert!(off.destroy && !off.create);
        assert!(control.plan(request(true), true).create);
    }

    #[test]
    fn a_failed_creation_waits_for_the_next_switch_on() {
        let mut control = MetaBodyControl::default();
        assert!(control.plan(request(true), true).create);
        control.creation_failed();
        assert_eq!(
            control.plan(request(true), true),
            MetaBodyActions::default()
        );
        let off = control.plan(request(false), true);
        assert!(!off.destroy);
        assert!(control.plan(request(true), true).create);
    }

    #[test]
    fn fidelity_and_height_are_applied_once_per_change() {
        let mut control = MetaBodyControl::default();
        let mut wanted = request(true);
        wanted.height_cm = 170;
        let first = control.plan(wanted, true);
        assert_eq!(first.suggest_height_cm, Some(170));
        wanted.high_fidelity = false;
        let low = control.plan(wanted, true);
        assert_eq!(low.request_fidelity, Some(false));
        assert_eq!(low.suggest_height_cm, None);
        wanted.height_cm = 0;
        let auto = control.plan(wanted, true);
        assert!(auto.reset_calibration);
        assert_eq!(auto.suggest_height_cm, None);
        assert_eq!(control.plan(wanted, true), MetaBodyActions::default());
    }

    #[test]
    fn a_reset_keeps_the_suggested_height() {
        let mut control = MetaBodyControl::default();
        let mut wanted = request(true);
        wanted.height_cm = 182;
        wanted.reset_serial = 4;
        let first = control.plan(wanted, true);
        assert!(
            !first.reset_calibration,
            "nothing to reset before the tracker"
        );
        wanted.reset_serial = 5;
        let reset = control.plan(wanted, true);
        assert!(reset.reset_calibration);
        assert_eq!(reset.suggest_height_cm, Some(182));
        // Without a height, only the reset.
        wanted.height_cm = 0;
        control.plan(wanted, true);
        wanted.reset_serial = 6;
        let reset = control.plan(wanted, true);
        assert!(reset.reset_calibration);
        assert_eq!(reset.suggest_height_cm, None);
    }

    #[test]
    fn joints_keep_only_valid_parts() {
        let all = u64::from(BODY_JOINT_KNOWN_FLAGS);
        let good = joint_sample(all | 0x100, [0.1, 1.0, -0.2], [0.0, 0.0, 0.0, 2.0]);
        assert_eq!(good.flags, BODY_JOINT_KNOWN_FLAGS);
        assert_eq!(good.orientation, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(good.position, [0.1, 1.0, -0.2]);

        let bad_position = joint_sample(all, [f32::NAN, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            bad_position.flags,
            BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_ORIENTATION_TRACKED
        );
        assert_eq!(bad_position.position, [0.0; 3]);

        let bad_rotation = joint_sample(all, [0.0, 1.0, 0.0], [0.0; 4]);
        assert_eq!(
            bad_rotation.flags,
            BODY_JOINT_POSITION_VALID | BODY_JOINT_POSITION_TRACKED
        );
        assert_eq!(bad_rotation.orientation, [0.0, 0.0, 0.0, 1.0]);

        let untracked = joint_sample(0, [0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(untracked, MetaBodyJointSample::MISSING);
    }

    #[test]
    fn the_seventeen_joints_come_from_their_openxr_slots() {
        let all = u64::from(BODY_JOINT_KNOWN_FLAGS);
        let joints = pick_joints(|index| (all, [index as f32, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        for joint in MetaBodyJoint::ALL {
            assert_eq!(
                joints[joint.index()].position[0],
                joint.openxr_index() as f32
            );
        }
    }

    #[test]
    fn confidence_is_clamped() {
        assert_eq!(confidence(f32::NAN), 0.0);
        assert_eq!(confidence(1.5), 1.0);
        assert_eq!(confidence(-0.1), 0.0);
        assert_eq!(confidence(0.4), 0.4);
    }

    #[test]
    fn the_skeleton_is_sent_once_per_change() {
        let mut watch = SkeletonWatch::default();
        assert!(!watch.due(false, 1));
        assert!(watch.due(true, 1));
        watch.sent(1);
        assert!(!watch.due(true, 1));
        assert!(watch.due(true, 2));
        watch.reset();
        assert!(watch.due(true, 1));
    }
}

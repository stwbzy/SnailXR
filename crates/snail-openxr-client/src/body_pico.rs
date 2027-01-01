//! PICO body tracking on the headset (`XR_BD_body_tracking`).
//!
//! PICO computes the body from its Motion Trackers. Its 24 joints are turned
//! here into the same 17 joints, rest pose and [`MetaBodyRequest`] as Meta's
//! ([`crate::body_meta`]), so the wire, the supervisor and the leg lock on the
//! PC (FBT-E) work unchanged.
//!
//! Three things differ from Meta:
//!
//! - There is no rest pose to read. The specification fixes the axes instead:
//!   in a T-pose, +X is the right of the body, +Y up and +Z its back. The rest
//!   pose is measured from the live joints with that ([`RestPose`]).
//! - There is no confidence. [`BodyState`] takes its place: without paired,
//!   worn and calibrated Motion Trackers the runtime still returns joints, and
//!   they must not reach the game.
//! - There is no height, fidelity or reset. «Reset calibration» opens the
//!   calibration app of PICO.
//!
//! Written from the specification and from what other projects measured; never
//! run on a PICO. Everything that is not an OpenXR call lives above the
//! `device` module so it is tested on the PC.

use snail_core::{
    MetaBodyCalibration, MetaBodyJoint, MetaBodyJointSample, MetaBodyRequest,
    MetaBodySkeletonSnapshot, BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_VALID,
    META_BODY_JOINT_COUNT,
};

/// `XR_BODY_JOINT_COUNT_BD`.
pub(crate) const JOINT_COUNT: usize = 24;
/// Joints of a `BODY_WITHOUT_ARM` tracker: the first ones.
pub(crate) const JOINT_COUNT_WITHOUT_ARMS: usize = 16;
/// Joints with a place in the rest pose: up to the elbows.
const REST_JOINTS: usize = 20;

const PELVIS: usize = 0;

/// Confidence of a body PICO calls limited: under the «Stable» supervisor,
/// which holds it, and over the other two, which smooth it more.
const LIMITED_CONFIDENCE: f32 = 0.55;

/// Index of `joint` in the `XrBodyJointBD` array.
pub(crate) const fn bd_index(joint: MetaBodyJoint) -> usize {
    use MetaBodyJoint as J;
    match joint {
        J::Hips => PELVIS,
        J::SpineMiddle => 6,
        J::Chest => 9,
        J::Neck => 12,
        J::Head => 15,
        J::LeftArmUpper => 16,
        J::LeftArmLower => 18,
        J::RightArmUpper => 17,
        J::RightArmLower => 19,
        J::LeftUpperLeg => 1,
        J::LeftLowerLeg => 4,
        J::LeftFootAnkle => 7,
        J::LeftFootBall => 10,
        J::RightUpperLeg => 2,
        J::RightLowerLeg => 5,
        J::RightFootAnkle => 8,
        J::RightFootBall => 11,
    }
}

/// The 17 joints the PC needs.
pub(crate) fn pick_joints(
    joints: &[MetaBodyJointSample; JOINT_COUNT],
) -> [MetaBodyJointSample; META_BODY_JOINT_COUNT] {
    MetaBodyJoint::ALL.map(|joint| joints[bd_index(joint)])
}

/// The request without what PICO cannot do. A height would otherwise end in a
/// calibration reset, which here opens another app.
pub(crate) const fn request(request: MetaBodyRequest) -> MetaBodyRequest {
    MetaBodyRequest {
        height_cm: 0,
        ..request
    }
}

// -------------------------------------------------------------------- State

/// What `xrGetBodyTrackingStateBD` says.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum BodyState {
    /// The runtime does not tell: the joints decide.
    #[default]
    Unknown,
    /// No body, with the reason the runtime gives. A PICO 4 Pro answers 0
    /// both without trackers and with trackers that are not calibrated.
    Missing(i32),
    Valid,
    Limited(i32),
}

impl BodyState {
    /// From `XrBodyTrackingStatusBD` and `XrBodyTrackingMessageBD`.
    pub(crate) const fn from_raw(status: i32, message: i32) -> Self {
        match status {
            0 => Self::Missing(message),
            1 => Self::Valid,
            2 => Self::Limited(message),
            _ => Self::Unknown,
        }
    }

    /// Whether the joints are a body. `hips_valid`: the runtime places them.
    pub(crate) const fn active(self, hips_valid: bool) -> bool {
        hips_valid && !matches!(self, Self::Missing(_))
    }

    pub(crate) const fn confidence(self) -> f32 {
        match self {
            Self::Unknown | Self::Valid => 1.0,
            Self::Limited(_) => LIMITED_CONFIDENCE,
            Self::Missing(_) => 0.0,
        }
    }

    pub(crate) const fn calibration(self) -> MetaBodyCalibration {
        match self {
            Self::Valid | Self::Limited(_) => MetaBodyCalibration::Valid,
            Self::Missing(1) => MetaBodyCalibration::Invalid,
            Self::Unknown | Self::Missing(_) => MetaBodyCalibration::Unknown,
        }
    }

    /// For the log.
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::Unknown => "the runtime does not tell",
            Self::Valid => "tracking",
            Self::Missing(message) | Self::Limited(message) => match message {
                0 => "no reason given (trackers off, not worn or not calibrated)",
                1 => "the trackers are not calibrated",
                2 => "not enough trackers",
                3 => "a tracker is not in tracking mode",
                4 => "a tracker stays out of sight",
                5 => "a tracker sends bad data",
                6 => "the user may have changed",
                7 => "the pose is abnormal",
                _ => "unknown reason",
            },
        }
    }
}

// ---------------------------------------------------------------- Rest pose

type Vec3 = [f32; 3];

/// Parent of each joint and its place from it in the T-pose of an average
/// adult, metres. Parents come before their children.
const BONES: [(usize, Vec3); REST_JOINTS] = [
    (PELVIS, [0.0, 0.95, 0.0]),
    (0, [-0.07, -0.09, 0.0]),
    (0, [0.07, -0.09, 0.0]),
    (0, [0.0, 0.11, 0.0]),
    (1, [0.0, -0.40, 0.0]),
    (2, [0.0, -0.40, 0.0]),
    (3, [0.0, 0.14, 0.0]),
    (4, [0.0, -0.42, 0.0]),
    (5, [0.0, -0.42, 0.0]),
    (6, [0.0, 0.06, 0.0]),
    (7, [0.0, -0.06, -0.13]),
    (8, [0.0, -0.06, -0.13]),
    (9, [0.0, 0.21, 0.0]),
    (9, [-0.08, 0.12, 0.0]),
    (9, [0.08, 0.12, 0.0]),
    (12, [0.0, 0.10, -0.03]),
    (13, [-0.11, 0.03, 0.0]),
    (14, [0.11, 0.03, 0.0]),
    (16, [-0.27, 0.0, 0.0]),
    (17, [0.27, 0.0, 0.0]),
];
/// Believable bone lengths, metres.
const BONE_RANGE: core::ops::RangeInclusive<f32> = 0.01..=1.0;
/// A measured bone this far off its direction (cosine, 45°) means its joint
/// does not use the axes of the specification; only its length is used.
const MIN_AGREEMENT: f32 = 0.7;
/// A bone is another one from this change on, whichever is larger.
const LENGTH_CHANGE: f32 = 0.05;
const LENGTH_CHANGE_M: f32 = 0.01;
/// The bones must differ for this many samples in a row (about a second):
/// one bad sample is not a new user.
const CHANGED_SAMPLES: u32 = 72;

/// Bones as the live joints show them, in the axes of their parent.
type Measured = [Option<Vec3>; REST_JOINTS];

fn length(v: Vec3) -> f32 {
    dot(v, v).sqrt()
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `v` in the axes of the unit quaternion `q`.
fn unrotate([x, y, z, w]: [f32; 4], v: Vec3) -> Vec3 {
    let cross = |a: Vec3, b: Vec3| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let axis = [-x, -y, -z];
    let t = cross(axis, v).map(|c| 2.0 * c);
    let u = cross(axis, t);
    [
        v[0] + w * t[0] + u[0],
        v[1] + w * t[1] + u[1],
        v[2] + w * t[2] + u[2],
    ]
}

fn measure(joints: &[MetaBodyJointSample; JOINT_COUNT]) -> Measured {
    core::array::from_fn(|child| {
        if child == PELVIS {
            return None;
        }
        let (parent, child) = (&joints[BONES[child].0], &joints[child]);
        let usable = parent.flags & BODY_JOINT_POSITION_VALID != 0
            && parent.flags & BODY_JOINT_ORIENTATION_VALID != 0
            && child.flags & BODY_JOINT_POSITION_VALID != 0;
        if !usable {
            return None;
        }
        let bone = core::array::from_fn(|i| child.position[i] - parent.position[i]);
        let bone = unrotate(parent.orientation, bone);
        BONE_RANGE.contains(&length(bone)).then_some(bone)
    })
}

/// The T-pose of the user, standing in for `xrGetBodySkeletonFB`.
///
/// A bone keeps its place in the axes of its parent in any pose, so one
/// sample is enough, whatever the user is doing. It is measured again only
/// when the bones change: PICO scales the body when it is calibrated.
#[derive(Clone, Debug, Default)]
pub(crate) struct RestPose {
    bones: Option<Measured>,
    /// Samples in a row whose bones were others.
    changed: u32,
    count: u32,
}

impl RestPose {
    /// Takes the joints of an active body. Returns whether the pose is new.
    pub(crate) fn update(&mut self, joints: &[MetaBodyJointSample; JOINT_COUNT]) -> bool {
        let measured = measure(joints);
        let Some(current) = &self.bones else {
            self.accept(measured);
            return true;
        };
        let changed = measured
            .iter()
            .zip(current)
            .any(|(new, old)| match (new, old) {
                (Some(new), Some(old)) => {
                    let (new, old) = (length(*new), length(*old));
                    (new - old).abs() > (old * LENGTH_CHANGE).max(LENGTH_CHANGE_M)
                }
                // First time this bone is seen.
                (Some(_), None) => true,
                (None, _) => false,
            });
        self.changed = if changed { self.changed + 1 } else { 0 };
        if self.changed < CHANGED_SAMPLES {
            return false;
        }
        // A bone out of sight right now keeps its length.
        let merged = core::array::from_fn(|i| measured[i].or(current[i]));
        self.accept(merged);
        true
    }

    fn accept(&mut self, bones: Measured) {
        self.bones = Some(bones);
        self.changed = 0;
        self.count = self.count.wrapping_add(1);
    }

    /// `skeleton_changed_count` of the current pose; 0 before the first.
    pub(crate) const fn count(&self) -> u32 {
        self.count
    }

    /// Bones measured, and how many of them point where the specification
    /// says. Fewer means the axes of the joints are others.
    pub(crate) fn agreement(&self) -> (usize, usize) {
        let bones = self.bones.iter().flatten().zip(BONES);
        bones.fold((0, 0), |(seen, agree), (bone, (_, rest))| match bone {
            Some(bone) => (seen + 1, agree + usize::from(agrees(*bone, rest))),
            None => (seen, agree),
        })
    }

    /// `None` before the first body.
    pub(crate) fn skeleton(&self) -> Option<MetaBodySkeletonSnapshot> {
        let bones = self.bones.as_ref()?;
        let mut at = [[0.0; 3]; REST_JOINTS];
        for (joint, (parent, rest)) in BONES.into_iter().enumerate() {
            let bone = match bones[joint] {
                Some(bone) if agrees(bone, rest) => bone,
                Some(bone) => rest.map(|c| c * length(bone) / length(rest)),
                None => rest,
            };
            // The pelvis is its own parent, still at the origin.
            at[joint] = core::array::from_fn(|i| at[parent][i] + bone[i]);
        }
        Some(MetaBodySkeletonSnapshot {
            skeleton_changed_count: self.count,
            joints: MetaBodyJoint::ALL.map(|joint| (at[bd_index(joint)], [0.0, 0.0, 0.0, 1.0])),
        })
    }
}

fn agrees(bone: Vec3, rest: Vec3) -> bool {
    dot(bone, rest) >= MIN_AGREEMENT * length(bone) * length(rest)
}

#[cfg(target_os = "android")]
pub(crate) mod device {
    //! The OpenXR calls.
    //!
    //! `xrGetBodyTrackingStateBD` and the calibration app have two versions.
    //! Khronos registered them as `XR_BD_body_tracking_auxiliary_metrics`.
    //! Runtimes without that extension (PICO OS 5.13) have them too, with
    //! other parameters and no extension: same name, another ABI.

    use std::ffi::{c_char, c_void, CStr};
    use std::ptr;
    use std::time::{Duration, Instant};

    use openxr as xr;
    use openxr::sys;
    use openxr::sys::Handle as _;
    use snail_core::{
        MetaBodyFidelity, MetaBodyJointSample, MetaBodySkeletonSnapshot,
        BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_VALID, META_BODY_JOINT_COUNT,
    };

    use super::{BodyState, RestPose, JOINT_COUNT, JOINT_COUNT_WITHOUT_ARMS, PELVIS};
    use crate::body_meta::device::{LocateCost, LocatedBody};
    use crate::body_meta::joint_sample;

    /// NUL-terminated like the names in `xr::ExtensionSet::other`.
    pub(crate) const METRICS_EXTENSION: &[u8] = b"XR_BD_body_tracking_auxiliary_metrics\0";
    /// `XR_TYPE_BODY_TRACKING_STATE_BD`.
    const TYPE_STATE: i32 = 1_000_395_004;
    /// `MOTION_TRACKER_2`, the flag of the older calibration call.
    const CALIBRATE_MOTION_TRACKERS: i32 = 1;
    const STATE_EVERY: Duration = Duration::from_millis(250);

    /// `XrBodyTrackingStateBD`.
    #[repr(C)]
    struct TrackingState {
        ty: sys::StructureType,
        next: *mut c_void,
        status: i32,
        message: i32,
    }

    /// Room for a whole structure, should a runtime write one where the older
    /// call takes an `int32_t`.
    #[repr(C, align(8))]
    struct Padded([i32; 16]);

    type GetState = unsafe extern "system" fn(sys::Session, *mut TrackingState) -> sys::Result;
    type GetStateOld = unsafe extern "system" fn(sys::Instance, *mut i32, *mut i32) -> sys::Result;
    type Calibrate = unsafe extern "system" fn(sys::Session) -> sys::Result;
    type CalibrateOld = unsafe extern "system" fn(sys::Instance, *const c_char, i32) -> sys::Result;

    /// The functions of whichever version the runtime has.
    enum Metrics {
        Registered {
            session: sys::Session,
            state: Option<GetState>,
            calibrate: Option<Calibrate>,
        },
        Older {
            instance: sys::Instance,
            state: Option<GetStateOld>,
            calibrate: Option<CalibrateOld>,
        },
    }

    impl Metrics {
        fn load<G>(instance: &xr::Instance, session: &xr::Session<G>, registered: bool) -> Self {
            const STATE: &CStr = c"xrGetBodyTrackingStateBD";
            const CALIBRATE: &CStr = c"xrStartBodyTrackingCalibrationAppBD";
            const CALIBRATE_OLD: &CStr = c"xrStartBodyTrackingCalibAppBD";
            if registered {
                // SAFETY: the extension is enabled, so these names have the
                // signatures of the Khronos registry.
                unsafe {
                    Self::Registered {
                        session: session.as_raw(),
                        state: function(instance, STATE).map(|f| {
                            std::mem::transmute::<unsafe extern "system" fn(), GetState>(f)
                        }),
                        calibrate: function(instance, CALIBRATE).map(|f| {
                            std::mem::transmute::<unsafe extern "system" fn(), Calibrate>(f)
                        }),
                    }
                }
            } else {
                // SAFETY: a PICO runtime without the extension that still
                // exports these names uses the older signatures.
                unsafe {
                    Self::Older {
                        instance: instance.as_raw(),
                        state: function(instance, STATE).map(|f| {
                            std::mem::transmute::<unsafe extern "system" fn(), GetStateOld>(f)
                        }),
                        calibrate: function(instance, CALIBRATE_OLD).map(|f| {
                            std::mem::transmute::<unsafe extern "system" fn(), CalibrateOld>(f)
                        }),
                    }
                }
            }
        }

        /// `None` if the runtime does not tell.
        fn state(&self) -> Result<Option<BodyState>, sys::Result> {
            let (result, status, message) = match *self {
                Self::Registered { session, state, .. } => {
                    let Some(get) = state else {
                        return Ok(None);
                    };
                    let mut value = TrackingState {
                        ty: sys::StructureType::from_raw(TYPE_STATE),
                        next: ptr::null_mut(),
                        status: 0,
                        message: 0,
                    };
                    // SAFETY: live session; `value` outlives the call.
                    let result = unsafe { get(session, &mut value) };
                    (result, value.status, value.message)
                }
                Self::Older {
                    instance, state, ..
                } => {
                    let Some(get) = state else {
                        return Ok(None);
                    };
                    let (mut status, mut message) = (Padded([0; 16]), Padded([0; 16]));
                    // SAFETY: live instance; both buffers outlive the call.
                    let result =
                        unsafe { get(instance, status.0.as_mut_ptr(), message.0.as_mut_ptr()) };
                    (result, status.0[0], message.0[0])
                }
            };
            if result == sys::Result::SUCCESS {
                Ok(Some(BodyState::from_raw(status, message)))
            } else {
                Err(result)
            }
        }

        fn calibrate(&self) {
            let result = match *self {
                Self::Registered {
                    session,
                    calibrate: Some(start),
                    ..
                } => {
                    // SAFETY: live session.
                    unsafe { start(session) }
                }
                Self::Older {
                    instance,
                    calibrate: Some(start),
                    ..
                } => {
                    // SAFETY: live instance; the package name is a
                    // NUL-terminated constant.
                    unsafe { start(instance, c"".as_ptr(), CALIBRATE_MOTION_TRACKERS) }
                }
                _ => {
                    log::warn!("PICO body: this runtime cannot open the calibration app");
                    return;
                }
            };
            log::info!("PICO body: calibration app: {result:?}");
        }
    }

    fn function(instance: &xr::Instance, name: &CStr) -> Option<unsafe extern "system" fn()> {
        let mut function = None;
        // SAFETY: valid instance and NUL-terminated name; `function` is
        // writable for the call.
        let result = unsafe {
            (instance.entry().fp().get_instance_proc_addr)(
                instance.as_raw(),
                name.as_ptr(),
                &mut function,
            )
        };
        let function = function.filter(|_| result == sys::Result::SUCCESS);
        if function.is_none() {
            log::info!("PICO body: no {name:?} ({result:?})");
        }
        function
    }

    /// An `XrBodyTrackerBD`, destroyed on drop.
    pub(crate) struct PicoBodyTracker {
        tracker: sys::BodyTrackerBD,
        body: xr::raw::BodyTrackingBD,
        locations: [sys::BodyJointLocationBD; JOINT_COUNT],
        /// Joints of the set: the array above may have unused ones.
        joint_count: usize,
        metrics: Metrics,
        state: BodyState,
        state_read: Option<Instant>,
        state_failed: bool,
        rest: RestPose,
        cost: LocateCost,
    }

    impl PicoBodyTracker {
        /// `metrics_enabled`: [`METRICS_EXTENSION`] was enabled with
        /// `instance`.
        pub(crate) fn create<G>(
            instance: &xr::Instance,
            system: xr::SystemId,
            session: &xr::Session<G>,
            metrics_enabled: bool,
        ) -> Result<Self, String> {
            let body = instance
                .exts()
                .bd_body_tracking
                .ok_or("XR_BD_body_tracking is not enabled")?;
            if !supported(instance, system)? {
                return Err("this headset has no body tracking".into());
            }
            let mut tracker = sys::BodyTrackerBD::NULL;
            let mut joint_count = JOINT_COUNT;
            let mut create = |joint_set| {
                let info = sys::BodyTrackerCreateInfoBD {
                    ty: sys::BodyTrackerCreateInfoBD::TYPE,
                    next: ptr::null(),
                    joint_set,
                };
                // SAFETY: the extension is enabled; `info` and `tracker`
                // outlive the call.
                unsafe { (body.create_body_tracker)(session.as_raw(), &info, &mut tracker) }
            };
            let mut result = create(sys::BodyJointSetBD::FULL_BODY_JOINTS);
            if result != sys::Result::SUCCESS {
                log::warn!("PICO body with arms: {result:?}; trying without");
                joint_count = JOINT_COUNT_WITHOUT_ARMS;
                result = create(sys::BodyJointSetBD::BODY_WITHOUT_ARM);
            }
            if result != sys::Result::SUCCESS {
                return Err(format!("xrCreateBodyTrackerBD returned {result:?}"));
            }
            log::info!("PICO body: {joint_count} joints, metrics extension={metrics_enabled}");
            Ok(Self {
                tracker,
                body,
                locations: [sys::BodyJointLocationBD::default(); JOINT_COUNT],
                joint_count,
                metrics: Metrics::load(instance, session, metrics_enabled),
                state: BodyState::Unknown,
                state_read: None,
                state_failed: false,
                rest: RestPose::default(),
                cost: LocateCost::new("xrLocateBodyJointsBD"),
            })
        }

        pub(crate) fn open_calibration(&self) {
            self.metrics.calibrate();
        }

        fn refresh_state(&mut self) {
            let now = Instant::now();
            if self
                .state_read
                .is_some_and(|at| now.duration_since(at) < STATE_EVERY)
            {
                return;
            }
            let first = self.state_read.replace(now).is_none();
            // A failed call says nothing new about the trackers.
            let state = match self.metrics.state() {
                Ok(state) => state.unwrap_or_default(),
                Err(error) => {
                    if !self.state_failed {
                        self.state_failed = true;
                        log::warn!("xrGetBodyTrackingStateBD returned {error:?}");
                    }
                    return;
                }
            };
            if first || state != self.state {
                log::info!("PICO body: {state:?}: {}", state.reason());
            }
            self.state = state;
        }

        /// Joints at `time` in `space`; `None` if the call fails.
        pub(crate) fn locate(&mut self, space: &xr::Space, time: xr::Time) -> Option<LocatedBody> {
            self.refresh_state();
            let info = sys::BodyJointsLocateInfoBD {
                ty: sys::BodyJointsLocateInfoBD::TYPE,
                next: ptr::null(),
                base_space: space.as_raw(),
                time,
            };
            let mut locations = sys::BodyJointLocationsBD {
                ty: sys::BodyJointLocationsBD::TYPE,
                next: ptr::null_mut(),
                all_joint_poses_tracked: sys::FALSE,
                joint_location_count: self.joint_count as u32,
                joint_locations: self.locations.as_mut_ptr(),
            };
            let started = Instant::now();
            // SAFETY: live tracker and space; the array has at least
            // `joint_count` locations and outlives the call.
            let result =
                unsafe { (self.body.locate_body_joints)(self.tracker, &info, &mut locations) };
            self.cost.add(started.elapsed(), result);
            if result != sys::Result::SUCCESS {
                return None;
            }
            // Joints outside the set keep their empty flags.
            let joints = self.locations.map(|joint| {
                let (p, q) = (joint.pose.position, joint.pose.orientation);
                joint_sample(
                    joint.location_flags.into_raw(),
                    [p.x, p.y, p.z],
                    [q.x, q.y, q.z, q.w],
                )
            });
            let valid = BODY_JOINT_POSITION_VALID | BODY_JOINT_ORIENTATION_VALID;
            let active = self.state.active(joints[PELVIS].flags & valid == valid);
            if active && self.rest.update(&joints) {
                let (seen, agree) = self.rest.agreement();
                log::info!(
                    "PICO body: rest pose {}: {agree} of {seen} bones along the specified axes",
                    self.rest.count()
                );
            }
            Some(LocatedBody {
                active,
                confidence: self.state.confidence(),
                skeleton_changed_count: self.rest.count(),
                fidelity: MetaBodyFidelity::Unknown,
                calibration: self.state.calibration(),
                joints: if active {
                    super::pick_joints(&joints)
                } else {
                    [MetaBodyJointSample::MISSING; META_BODY_JOINT_COUNT]
                },
            })
        }

        pub(crate) fn skeleton(&self) -> Option<MetaBodySkeletonSnapshot> {
            self.rest.skeleton()
        }
    }

    /// `XrSystemBodyTrackingPropertiesBD`.
    fn supported(instance: &xr::Instance, system: xr::SystemId) -> Result<bool, String> {
        let mut body = sys::SystemBodyTrackingPropertiesBD {
            ty: sys::SystemBodyTrackingPropertiesBD::TYPE,
            next: ptr::null_mut(),
            supports_body_tracking: sys::FALSE,
        };
        let mut properties = sys::SystemProperties::out(ptr::addr_of_mut!(body).cast());
        // SAFETY: valid instance and system; `properties` is initialized up to
        // `next`, whose structure belongs to an enabled extension and outlives
        // the call.
        let result = unsafe {
            (instance.fp().get_system_properties)(
                instance.as_raw(),
                system,
                properties.as_mut_ptr(),
            )
        };
        if result != sys::Result::SUCCESS {
            return Err(format!("xrGetSystemProperties returned {result:?}"));
        }
        Ok(body.supports_body_tracking != sys::FALSE)
    }

    impl Drop for PicoBodyTracker {
        fn drop(&mut self) {
            // SAFETY: created by `create` and destroyed only here.
            let result = unsafe { (self.body.destroy_body_tracker)(self.tracker) };
            if result != sys::Result::SUCCESS {
                log::warn!("xrDestroyBodyTrackerBD returned {result:?}");
            }
        }
    }
}

#[cfg(test)]
#[path = "body_pico_tests.rs"]
mod tests;

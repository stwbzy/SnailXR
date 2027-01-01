//! Meta body tracking on the headset (FBT Meta XR, MF-2).
//!
//! The render thread locates the body ([`snail_openxr_client`]) and hands the
//! latest joints to [`MetaBodyLink`]; the network worker takes them and sends
//! `BodyJoints` (unreliable, latest wins) and, when the skeleton changes,
//! `BodySkeleton` (reliable). Nothing runs unless the PC chose the Meta
//! source (setting 38 = 4) in a session that negotiated `META_BODY_V1`.
//!
//! On a PICO the same setting selects its own body tracking ([`on_pico`]):
//! the joints are the same by the time they get here.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use snail_core::{
    MetaBodyCalibration, MetaBodyFidelity, MetaBodyJointSample, MetaBodyRequest,
    MetaBodySkeletonSnapshot, MetaBodySnapshot, BODY_JOINT_KNOWN_FLAGS,
    BODY_JOINT_ORIENTATION_TRACKED, BODY_JOINT_ORIENTATION_VALID, META_BODY_JOINT_COUNT,
};
use snail_protocol::{
    BodyCalibration, BodyFidelity, BodyJoint, BodyJointsPacket, BodySkeleton, BodySkeletonJoint,
    Message, PackedQuat, Sequence, SettingId, SettingValue,
};

/// Set once at startup, before the menu and the session.
static ON_PICO: AtomicBool = AtomicBool::new(false);

/// The body comes from PICO Motion Trackers and not from Meta.
pub(crate) fn on_pico() -> bool {
    ON_PICO.load(Ordering::Relaxed)
}

#[cfg(target_os = "android")]
pub(crate) fn set_source(source: Option<snail_openxr_client::BodyTrackingSource>) {
    let pico = source == Some(snail_openxr_client::BodyTrackingSource::Pico);
    ON_PICO.store(pico, Ordering::Relaxed);
}

/// Value of [`SettingId::BODY_SOURCE`] that selects the headset.
const BODY_SOURCE_META: u8 = 4;

/// Shared between the render thread, the menu and the network worker.
#[derive(Clone, Debug)]
pub(crate) struct MetaBodyLink {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    /// The current session negotiated `META_BODY_V1`.
    negotiated: AtomicBool,
    /// `debug=meta_body`: run whatever the PC chose (MF-0).
    forced: AtomicBool,
    /// Setting 38 is Meta.
    source_meta: AtomicBool,
    /// Setting 45 (default on).
    high_fidelity: AtomicBool,
    /// Setting 37; zero lets the runtime guess.
    height_cm: AtomicU32,
    /// Bumped by «Reiniciar calibración».
    reset_serial: AtomicU32,
    joints: Mutex<Option<MetaBodySnapshot>>,
    /// Latest rest pose and a serial that changes with it.
    skeleton: Mutex<Option<(u64, MetaBodySkeletonSnapshot)>>,
    skeleton_serial: AtomicU64,
}

impl Default for MetaBodyLink {
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                negotiated: AtomicBool::new(false),
                forced: AtomicBool::new(false),
                source_meta: AtomicBool::new(false),
                high_fidelity: AtomicBool::new(true),
                height_cm: AtomicU32::new(0),
                reset_serial: AtomicU32::new(0),
                joints: Mutex::new(None),
                skeleton: Mutex::new(None),
                skeleton_serial: AtomicU64::new(0),
            }),
        }
    }
}

impl MetaBodyLink {
    pub(crate) fn set_negotiated(&self, negotiated: bool) {
        self.shared.negotiated.store(negotiated, Ordering::Release);
    }

    /// Meta joints should reach the PC: negotiated and chosen.
    pub(crate) fn streaming(&self) -> bool {
        self.shared.negotiated.load(Ordering::Acquire)
            && self.shared.source_meta.load(Ordering::Acquire)
    }

    /// `debug=meta_body`: the tracker runs without the PC asking for it. What
    /// reaches the PC does not change.
    pub(crate) fn force(&self) {
        self.shared.forced.store(true, Ordering::Release);
    }

    /// The tracker should run, permission aside.
    pub(crate) fn wanted(&self) -> bool {
        self.streaming() || self.shared.forced.load(Ordering::Acquire)
    }

    /// Follows settings 38, 45 and 37 from a `SettingsSnapshot`.
    pub(crate) fn sync_settings(&self, message: &Message<'_>) {
        let Message::SettingsSnapshot(snapshot) = message else {
            return;
        };
        for descriptor in snapshot.settings.iter() {
            match (descriptor.id, descriptor.value) {
                (SettingId::BODY_SOURCE, SettingValue::Enum(source)) => self
                    .shared
                    .source_meta
                    .store(source == BODY_SOURCE_META, Ordering::Release),
                (SettingId::BODY_META_FIDELITY, SettingValue::Bool(high)) => {
                    self.shared.high_fidelity.store(high, Ordering::Release);
                }
                (SettingId::BODY_HEIGHT_CM, SettingValue::U32(cm)) => {
                    self.shared.height_cm.store(cm, Ordering::Release);
                }
                _ => {}
            }
        }
    }

    /// «Reiniciar calibración»: the runtime forgets its body calibration.
    pub(crate) fn request_reset(&self) {
        self.shared.reset_serial.fetch_add(1, Ordering::AcqRel);
    }

    /// What the render thread should run, given the body tracking permission.
    pub(crate) fn request(&self, permission_granted: bool) -> MetaBodyRequest {
        MetaBodyRequest {
            enabled: self.wanted() && permission_granted,
            high_fidelity: self.shared.high_fidelity.load(Ordering::Acquire),
            height_cm: u16::try_from(self.shared.height_cm.load(Ordering::Acquire))
                .unwrap_or(u16::MAX),
            reset_serial: self.shared.reset_serial.load(Ordering::Acquire),
        }
    }

    /// Render thread: never blocks.
    pub(crate) fn publish(&self, snapshot: MetaBodySnapshot) {
        if let Ok(mut slot) = self.shared.joints.try_lock() {
            *slot = Some(snapshot);
        }
    }

    /// Network worker: the latest joints, once.
    pub(crate) fn take(&self) -> Option<MetaBodySnapshot> {
        self.shared
            .joints
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    /// Render thread: a new rest pose. Kept for later sessions.
    pub(crate) fn publish_skeleton(&self, skeleton: MetaBodySkeletonSnapshot) {
        let serial = self.shared.skeleton_serial.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut slot) = self.shared.skeleton.lock() {
            *slot = Some((serial, skeleton));
        }
    }

    /// Network worker: the latest rest pose if it is not `sent`.
    pub(crate) fn skeleton_after(
        &self,
        sent: Option<u64>,
    ) -> Option<(u64, MetaBodySkeletonSnapshot)> {
        let slot = self.shared.skeleton.try_lock().ok()?;
        slot.filter(|(serial, _)| Some(*serial) != sent)
    }
}

/// A `BodyJoints` packet from a located body.
pub(crate) fn pack_joints(snapshot: &MetaBodySnapshot, sequence: Sequence) -> BodyJointsPacket {
    let mut joints = [BodyJoint::MISSING; META_BODY_JOINT_COUNT];
    for (slot, sample) in joints.iter_mut().zip(&snapshot.joints) {
        *slot = pack_joint(sample);
    }
    BodyJointsPacket {
        sequence,
        pose_time: snapshot.pose_time,
        reference_space_generation: snapshot.reference_space_generation.get(),
        active: snapshot.active,
        paused: snapshot.paused && !snapshot.active,
        confidence: confidence_percent(snapshot.confidence),
        skeleton_changed_count: snapshot.skeleton_changed_count,
        fidelity: match snapshot.fidelity {
            MetaBodyFidelity::Unknown => BodyFidelity::Unknown,
            MetaBodyFidelity::Low => BodyFidelity::Low,
            MetaBodyFidelity::High => BodyFidelity::High,
        },
        calibration: match snapshot.calibration {
            MetaBodyCalibration::Unknown => BodyCalibration::Unknown,
            MetaBodyCalibration::Valid => BodyCalibration::Valid,
            MetaBodyCalibration::Calibrating => BodyCalibration::Calibrating,
            MetaBodyCalibration::Invalid => BodyCalibration::Invalid,
        },
        joints,
    }
}

fn pack_joint(sample: &MetaBodyJointSample) -> BodyJoint {
    if !sample.position.iter().all(|c| c.is_finite()) {
        return BodyJoint::MISSING;
    }
    let mut flags = sample.flags & BODY_JOINT_KNOWN_FLAGS;
    let orientation = match PackedQuat::from_xyzw(sample.orientation) {
        Some(packed) => packed,
        None => {
            flags &= !(BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_ORIENTATION_TRACKED);
            PackedQuat::IDENTITY
        }
    };
    BodyJoint {
        position: sample.position,
        orientation,
        flags,
    }
}

/// `0.0..=1.0` to `0..=100`; anything not finite is zero.
fn confidence_percent(confidence: f32) -> u8 {
    if confidence.is_finite() {
        (confidence.clamp(0.0, 1.0) * 100.0).round() as u8
    } else {
        0
    }
}

/// A `BodySkeleton` message from a rest pose, or `None` if a joint is not
/// finite (the PC would reject it).
pub(crate) fn pack_skeleton(
    skeleton: &MetaBodySkeletonSnapshot,
    sequence: Sequence,
) -> Option<BodySkeleton> {
    let mut joints = [BodySkeletonJoint {
        position: [0.0; 3],
        orientation: PackedQuat::IDENTITY,
    }; META_BODY_JOINT_COUNT];
    for (slot, (position, orientation)) in joints.iter_mut().zip(&skeleton.joints) {
        if !position.iter().all(|c| c.is_finite()) {
            return None;
        }
        *slot = BodySkeletonJoint {
            position: *position,
            orientation: PackedQuat::from_xyzw(*orientation).unwrap_or(PackedQuat::IDENTITY),
        };
    }
    Some(BodySkeleton {
        sequence,
        skeleton_changed_count: skeleton.skeleton_changed_count,
        joints,
    })
}

/// `com.oculus.permission.BODY_TRACKING`, asked for the first time Meta is
/// chosen, never at startup.
#[cfg(target_os = "android")]
pub(crate) mod permission {
    use std::ffi::{c_void, CStr};
    use std::ptr;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use jni_sys::{jobject, JNIEnv, JavaVM, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6};

    /// How often an ungranted permission is checked again.
    const RECHECK: Duration = Duration::from_secs(1);

    struct State {
        vm: *mut JavaVM,
        activity: jobject,
        granted: bool,
        requested: bool,
        checked_at: Option<Instant>,
        warned: bool,
    }

    // SAFETY: `vm` is the process `JavaVM*` and `activity` a global reference;
    // every use attaches the calling thread first.
    unsafe impl Send for State {}

    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// # Safety
    ///
    /// `vm` must be the process `JavaVM*` and `activity` a global reference
    /// to the running activity, alive for the whole process.
    pub(crate) unsafe fn install(vm: *mut c_void, activity: *mut c_void) {
        if let Ok(mut state) = STATE.lock() {
            *state = Some(State {
                vm: vm.cast(),
                activity: activity.cast(),
                granted: false,
                requested: false,
                checked_at: None,
                warned: false,
            });
        }
    }

    /// Whether body tracking may run. While `wanted` and not granted, checks
    /// at most once a second and shows the system prompt once.
    pub(crate) fn granted(wanted: bool) -> bool {
        let Ok(mut guard) = STATE.try_lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.granted || !wanted {
            return state.granted;
        }
        let now = Instant::now();
        if state
            .checked_at
            .is_some_and(|at| now.duration_since(at) < RECHECK)
        {
            return false;
        }
        state.checked_at = Some(now);
        match state.poll() {
            Ok(granted) => {
                if granted {
                    log::info!("Meta body tracking permission granted");
                }
                state.granted = granted;
            }
            Err(error) => {
                if !state.warned {
                    state.warned = true;
                    log::warn!("Meta body tracking permission check failed: {error}");
                }
            }
        }
        state.granted
    }

    impl State {
        fn poll(&mut self) -> Result<bool, &'static str> {
            let env = self.env()?;
            // SAFETY: `env` belongs to this thread and `activity` is a global
            // reference to the activity.
            unsafe {
                if call(env, self.activity, c"bodyTrackingPermissionGranted", c"()Z")? {
                    return Ok(true);
                }
                if !self.requested {
                    self.requested = true;
                    call(env, self.activity, c"requestBodyTrackingPermission", c"()Z")?;
                }
            }
            Ok(false)
        }

        fn env(&self) -> Result<*mut JNIEnv, &'static str> {
            if self.vm.is_null() || self.activity.is_null() {
                return Err("no JavaVM or activity");
            }
            let mut env: *mut c_void = ptr::null_mut();
            // SAFETY: `vm` is the process VM; out pointers are valid. A daemon
            // attachment needs no detach.
            unsafe {
                let invoke = &**self.vm;
                let get_env = invoke.GetEnv.ok_or("GetEnv missing")?;
                match get_env(self.vm, &mut env, JNI_VERSION_1_6) {
                    JNI_OK if !env.is_null() => return Ok(env.cast()),
                    JNI_EDETACHED => {}
                    _ => return Err("GetEnv failed"),
                }
                let attach = invoke
                    .AttachCurrentThreadAsDaemon
                    .ok_or("AttachCurrentThreadAsDaemon missing")?;
                if attach(self.vm, &mut env, ptr::null_mut()) != JNI_OK || env.is_null() {
                    return Err("AttachCurrentThreadAsDaemon failed");
                }
            }
            Ok(env.cast())
        }
    }

    /// Calls a `()Z` method of the activity.
    ///
    /// # Safety
    ///
    /// `env` must be the JNI environment of the calling thread.
    unsafe fn call(
        env: *mut JNIEnv,
        activity: jobject,
        name: &CStr,
        signature: &CStr,
    ) -> Result<bool, &'static str> {
        let jni = unsafe { &**env };
        let get_class = jni.GetObjectClass.ok_or("GetObjectClass missing")?;
        let get_method = jni.GetMethodID.ok_or("GetMethodID missing")?;
        let call_bool = jni.CallBooleanMethodA.ok_or("CallBooleanMethodA missing")?;
        let delete_local = jni.DeleteLocalRef.ok_or("DeleteLocalRef missing")?;
        let class = unsafe { get_class(env, activity) };
        unsafe { check(env)? };
        if class.is_null() {
            return Err("GetObjectClass returned null");
        }
        let method = unsafe { get_method(env, class, name.as_ptr(), signature.as_ptr()) };
        unsafe { delete_local(env, class) };
        unsafe { check(env)? };
        if method.is_null() {
            return Err("method not found");
        }
        let result = unsafe { call_bool(env, activity, method, ptr::null()) };
        unsafe { check(env)? };
        Ok(result != 0)
    }

    /// Clears a pending Java exception and reports it.
    unsafe fn check(env: *mut JNIEnv) -> Result<(), &'static str> {
        let jni = unsafe { &**env };
        let occurred = jni.ExceptionCheck.ok_or("ExceptionCheck missing")?;
        if unsafe { occurred(env) } != 0 {
            if let Some(clear) = jni.ExceptionClear {
                unsafe { clear(env) };
            }
            return Err("Java exception");
        }
        Ok(())
    }
}

/// Host builds have no permission to ask for.
#[cfg(not(target_os = "android"))]
pub(crate) mod permission {
    pub(crate) fn granted(_wanted: bool) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{
        ClockDomain, MetaBodyJoint, ReferenceSpaceGeneration, TimestampNs,
        BODY_JOINT_POSITION_TRACKED, BODY_JOINT_POSITION_VALID,
    };
    use snail_protocol::{
        SettingApply, SettingDescriptor, SettingRange, SettingsSnapshot, WireList,
    };

    const ALL_VALID: u8 = BODY_JOINT_ORIENTATION_VALID
        | BODY_JOINT_POSITION_VALID
        | BODY_JOINT_ORIENTATION_TRACKED
        | BODY_JOINT_POSITION_TRACKED;

    fn snapshot() -> MetaBodySnapshot {
        let mut joints = [MetaBodyJointSample::MISSING; META_BODY_JOINT_COUNT];
        for (index, joint) in joints.iter_mut().enumerate() {
            *joint = MetaBodyJointSample {
                position: [index as f32 * 0.1, 1.0, -0.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
                flags: ALL_VALID,
            };
        }
        MetaBodySnapshot {
            observed_time: TimestampNs::new(ClockDomain::Headset, 10),
            pose_time: TimestampNs::new(ClockDomain::Headset, 20),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            active: true,
            paused: false,
            confidence: 0.736,
            skeleton_changed_count: 3,
            fidelity: MetaBodyFidelity::High,
            calibration: MetaBodyCalibration::Calibrating,
            joints,
        }
    }

    #[test]
    fn joints_pack_with_their_header() {
        let packet = pack_joints(&snapshot(), Sequence::new(7));
        assert_eq!(packet.sequence, Sequence::new(7));
        assert_eq!(packet.pose_time, TimestampNs::new(ClockDomain::Headset, 20));
        assert_eq!(
            packet.reference_space_generation,
            ReferenceSpaceGeneration::INITIAL.get()
        );
        assert!(packet.active);
        assert_eq!(packet.confidence, 74);
        assert_eq!(packet.skeleton_changed_count, 3);
        assert_eq!(packet.fidelity, BodyFidelity::High);
        assert_eq!(packet.calibration, BodyCalibration::Calibrating);
        let foot = packet.joint(MetaBodyJoint::RightFootAnkle);
        assert!(foot.is_valid());
        assert_eq!(
            foot.position,
            [
                MetaBodyJoint::RightFootAnkle.index() as f32 * 0.1,
                1.0,
                -0.5
            ]
        );
    }

    #[test]
    fn a_rotation_that_cannot_pack_loses_only_its_orientation() {
        let mut body = snapshot();
        body.joints[0].orientation = [0.0; 4];
        body.joints[1].position = [f32::NAN, 0.0, 0.0];
        let packet = pack_joints(&body, Sequence::new(1));
        assert_eq!(
            packet.joints[0].flags,
            BODY_JOINT_POSITION_VALID | BODY_JOINT_POSITION_TRACKED
        );
        assert_eq!(packet.joints[0].orientation, PackedQuat::IDENTITY);
        assert_eq!(packet.joints[1], BodyJoint::MISSING);
    }

    #[test]
    fn confidence_is_a_clamped_percentage() {
        assert_eq!(confidence_percent(-1.0), 0);
        assert_eq!(confidence_percent(2.0), 100);
        assert_eq!(confidence_percent(f32::NAN), 0);
        assert_eq!(confidence_percent(0.5), 50);
    }

    #[test]
    fn skeleton_packs_or_refuses_non_finite_joints() {
        let mut skeleton = MetaBodySkeletonSnapshot {
            skeleton_changed_count: 4,
            joints: [([0.0, 0.9, 0.0], [0.0, 0.0, 0.0, 1.0]); META_BODY_JOINT_COUNT],
        };
        let packed = pack_skeleton(&skeleton, Sequence::new(2)).unwrap();
        assert_eq!(packed.skeleton_changed_count, 4);
        assert_eq!(packed.joints[5].position, [0.0, 0.9, 0.0]);
        skeleton.joints[5].0[1] = f32::INFINITY;
        assert!(pack_skeleton(&skeleton, Sequence::new(3)).is_none());
    }

    fn settings(values: &[(SettingId, SettingValue)]) -> Vec<SettingDescriptor> {
        values
            .iter()
            .map(|&(id, value)| SettingDescriptor {
                id,
                value,
                // Ranges do not matter to the link.
                range: SettingRange::Bool,
                apply: SettingApply::Live,
            })
            .collect()
    }

    fn snapshot_of(settings: &[SettingDescriptor]) -> Message<'_> {
        Message::SettingsSnapshot(SettingsSnapshot {
            sequence: Sequence::new(1),
            revision: 1,
            settings: WireList::new(settings),
        })
    }

    #[test]
    fn runs_only_when_negotiated_chosen_and_permitted() {
        let link = MetaBodyLink::default();
        let chosen = settings(&[
            (SettingId::BODY_SOURCE, SettingValue::Enum(4)),
            (SettingId::BODY_META_FIDELITY, SettingValue::Bool(false)),
            (SettingId::BODY_HEIGHT_CM, SettingValue::U32(172)),
        ]);
        link.sync_settings(&snapshot_of(&chosen));
        assert!(!link.request(true).enabled, "not negotiated");
        link.set_negotiated(true);
        assert!(!link.request(false).enabled, "no permission");
        let request = link.request(true);
        assert!(request.enabled);
        assert!(!request.high_fidelity);
        assert_eq!(request.height_cm, 172);

        let other = settings(&[(SettingId::BODY_SOURCE, SettingValue::Enum(2))]);
        link.sync_settings(&snapshot_of(&other));
        assert!(!link.request(true).enabled, "another source");
    }

    #[test]
    fn reset_bumps_the_serial() {
        let link = MetaBodyLink::default();
        let before = link.request(true).reset_serial;
        link.request_reset();
        assert_eq!(link.request(true).reset_serial, before + 1);
    }

    #[test]
    fn joints_are_taken_once_and_skeletons_until_sent() {
        let link = MetaBodyLink::default();
        link.publish(snapshot());
        assert!(link.take().is_some());
        assert!(link.take().is_none());

        assert!(link.skeleton_after(None).is_none());
        let rest = MetaBodySkeletonSnapshot {
            skeleton_changed_count: 1,
            joints: [([0.0; 3], [0.0, 0.0, 0.0, 1.0]); META_BODY_JOINT_COUNT],
        };
        link.publish_skeleton(rest);
        let (serial, _) = link.skeleton_after(None).unwrap();
        assert!(link.skeleton_after(Some(serial)).is_none());
        // A new session has sent nothing yet.
        assert!(link.skeleton_after(None).is_some());
        link.publish_skeleton(rest);
        assert!(link.skeleton_after(Some(serial)).is_some());
    }
}

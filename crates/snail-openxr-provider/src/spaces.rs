use super::*;
use snail_core::{Pose, PoseSample};
use snail_runtime::RigidTransform;

/// Standing eye height offset between floor-centered `STAGE` (`y = 0`) and
/// seated/head-height `LOCAL` (`y = 1.60 m`) during live `pose.sock` sessions,
/// matching `snail-vrclient`.
const SEATED_TO_STANDING_Y_METERS: f32 = 1.60;

pub(crate) fn identity_pose(position: [f32; 3]) -> xr::Posef {
    xr::Posef {
        orientation: xr::Quaternionf {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        position: xr::Vector3f {
            x: position[0],
            y: position[1],
            z: position[2],
        },
    }
}

pub(crate) fn valid_pose(pose: xr::Posef) -> bool {
    let q = pose.orientation;
    let norm = q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w;
    [
        pose.position.x,
        pose.position.y,
        pose.position.z,
        q.x,
        q.y,
        q.z,
        q.w,
    ]
    .iter()
    .all(|value| value.is_finite())
        && (norm - 1.0).abs() < 0.01
}

pub(crate) fn space(session: &SessionData, handle: xr::Space) -> Result<SpaceData, xr::Result> {
    session
        .spaces
        .iter()
        .flatten()
        .find(|value| value.handle == handle.into_raw())
        .copied()
        .ok_or(xr::Result::ERROR_HANDLE_INVALID)
}

#[derive(Clone, Copy)]
pub(crate) enum AnySpace {
    Reference(SpaceData),
    Action(ActionSpaceData),
}

pub(crate) fn resolve_any_space(
    session: &SessionData,
    handle: xr::Space,
) -> Result<AnySpace, xr::Result> {
    if let Ok(ref_space) = space(session, handle) {
        return Ok(AnySpace::Reference(ref_space));
    }
    if let Some(action_space) = session.actions.action_space(handle) {
        return Ok(AnySpace::Action(action_space));
    }
    Err(xr::Result::ERROR_HANDLE_INVALID)
}

fn reference_space_origin(
    space: SpaceData,
    live_stage_coords: bool,
    head: Option<PoseSample>,
) -> Result<Option<RigidTransform>, xr::Result> {
    let local_offset = space.pose_in_reference_space;
    match space.kind {
        xr::ReferenceSpaceType::VIEW => head
            .map(|head| RigidTransform::from_pose(head.pose)?.compose(local_offset))
            .transpose()
            .map_err(|_| xr::Result::ERROR_POSE_INVALID),
        xr::ReferenceSpaceType::STAGE | xr::ReferenceSpaceType::LOCAL_FLOOR => {
            Ok(Some(local_offset))
        }
        xr::ReferenceSpaceType::LOCAL => {
            if live_stage_coords {
                let stage_from_local = RigidTransform::new(
                    [0.0, SEATED_TO_STANDING_Y_METERS, 0.0],
                    Pose::IDENTITY.orientation,
                )
                .map_err(|_| xr::Result::ERROR_POSE_INVALID)?;
                stage_from_local
                    .compose(local_offset)
                    .map(Some)
                    .map_err(|_| xr::Result::ERROR_POSE_INVALID)
            } else {
                Ok(Some(local_offset))
            }
        }
        _ => Err(xr::Result::ERROR_REFERENCE_SPACE_UNSUPPORTED),
    }
}

fn native_pose(transform: RigidTransform) -> Result<xr::Posef, xr::Result> {
    let pose = transform
        .to_pose()
        .map_err(|_| xr::Result::ERROR_POSE_INVALID)?;
    Ok(xr::Posef {
        position: xr::Vector3f {
            x: pose.position[0],
            y: pose.position[1],
            z: pose.position[2],
        },
        orientation: xr::Quaternionf {
            x: pose.orientation[0],
            y: pose.orientation[1],
            z: pose.orientation[2],
            w: pose.orientation[3],
        },
    })
}

fn location_flags(sample: PoseSample) -> xr::SpaceLocationFlags {
    let mut flags = xr::SpaceLocationFlags::EMPTY;
    if sample.validity.position.is_valid() {
        flags |= xr::SpaceLocationFlags::POSITION_VALID;
    }
    if sample.validity.position.is_tracked() {
        flags |= xr::SpaceLocationFlags::POSITION_TRACKED;
    }
    if sample.validity.orientation.is_valid() {
        flags |= xr::SpaceLocationFlags::ORIENTATION_VALID;
    }
    if sample.validity.orientation.is_tracked() {
        flags |= xr::SpaceLocationFlags::ORIENTATION_TRACKED;
    }
    flags
}

fn view_flags(head: PoseSample) -> xr::ViewStateFlags {
    let mut flags = xr::ViewStateFlags::EMPTY;
    if head.validity.position.is_valid() {
        flags |= xr::ViewStateFlags::POSITION_VALID;
    }
    if head.validity.position.is_tracked() {
        flags |= xr::ViewStateFlags::POSITION_TRACKED;
    }
    if head.validity.orientation.is_valid() {
        flags |= xr::ViewStateFlags::ORIENTATION_VALID;
    }
    if head.validity.orientation.is_tracked() {
        flags |= xr::ViewStateFlags::ORIENTATION_TRACKED;
    }
    flags
}

fn rotate_vec_by_quat_inv(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    // Conjugate of unit quaternion [x, y, z, w] is [-x, -y, -z, w].
    let (qx, qy, qz, qw) = (-q[0], -q[1], -q[2], q[3]);
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

fn tracked_static_flags() -> xr::SpaceLocationFlags {
    xr::SpaceLocationFlags::ORIENTATION_VALID
        | xr::SpaceLocationFlags::POSITION_VALID
        | xr::SpaceLocationFlags::ORIENTATION_TRACKED
        | xr::SpaceLocationFlags::POSITION_TRACKED
}

pub(super) unsafe extern "system" fn reference_spaces(
    handle: xr::Session,
    capacity: u32,
    count: *mut u32,
    values: *mut xr::ReferenceSpaceType,
) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(state.session(handle));
    // SAFETY: forwarded valid usage array/count storage is checked by enumerate.
    unsafe {
        enumerate(
            &[
                xr::ReferenceSpaceType::VIEW,
                xr::ReferenceSpaceType::LOCAL,
                xr::ReferenceSpaceType::STAGE,
                xr::ReferenceSpaceType::LOCAL_FLOOR,
            ],
            capacity,
            count,
            values,
        )
    }
}

pub(super) unsafe extern "system" fn reference_space_bounds_rect(
    handle: xr::Session,
    kind: xr::ReferenceSpaceType,
    bounds: *mut xr::Extent2Df,
) -> xr::Result {
    if bounds.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    xr_try!(state.session(handle));
    match kind {
        xr::ReferenceSpaceType::STAGE => {
            // SAFETY: caller owns writable `Extent2Df`.
            unsafe {
                *bounds = xr::Extent2Df {
                    width: 2.0,
                    height: 2.0,
                };
            }
            xr::Result::SUCCESS
        }
        xr::ReferenceSpaceType::LOCAL
        | xr::ReferenceSpaceType::VIEW
        | xr::ReferenceSpaceType::LOCAL_FLOOR => {
            // SAFETY: caller owns writable `Extent2Df`.
            unsafe {
                *bounds = xr::Extent2Df {
                    width: 0.0,
                    height: 0.0,
                };
            }
            xr::Result::SPACE_BOUNDS_UNAVAILABLE
        }
        _ => xr::Result::ERROR_REFERENCE_SPACE_UNSUPPORTED,
    }
}

pub(super) unsafe extern "system" fn create_space(
    handle: xr::Session,
    info: *const xr::ReferenceSpaceCreateInfo,
    output: *mut xr::Space,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: the creation input is initialized/readable during this call.
    let info = unsafe { &*info };
    if info.ty != xr::ReferenceSpaceCreateInfo::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !matches!(
        info.reference_space_type,
        xr::ReferenceSpaceType::LOCAL
            | xr::ReferenceSpaceType::STAGE
            | xr::ReferenceSpaceType::VIEW
            | xr::ReferenceSpaceType::LOCAL_FLOOR
    ) {
        return xr::Result::ERROR_REFERENCE_SPACE_UNSUPPORTED;
    }
    if !valid_pose(info.pose_in_reference_space) {
        return xr::Result::ERROR_POSE_INVALID;
    }
    let p = info.pose_in_reference_space.position;
    let q = info.pose_in_reference_space.orientation;
    let pose_xf = xr_try!(RigidTransform::new([p.x, p.y, p.z], [q.x, q.y, q.z, q.w])
        .map_err(|_| xr::Result::ERROR_POSE_INVALID));
    let mut state = xr_try!(locked());
    let Some(index) = xr_try!(state.session(handle))
        .spaces
        .iter()
        .position(Option::is_none)
    else {
        return xr::Result::ERROR_LIMIT_REACHED;
    };
    let id = xr_try!(state.handle());
    let session = xr_try!(state.session(handle));
    let logical_id = session.next_space_id;
    session.next_space_id = xr_try!(logical_id
        .checked_add(1)
        .ok_or(xr::Result::ERROR_LIMIT_REACHED));
    session.spaces[index] = Some(SpaceData {
        handle: id,
        logical_id,
        kind: info.reference_space_type,
        offset: [p.x, p.y, p.z],
        pose_in_reference_space: pose_xf,
    });
    // SAFETY: output is writable handle storage; no native pointer escapes.
    unsafe {
        *output = xr::Space::from_raw(id);
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn destroy_space(handle: xr::Space) -> xr::Result {
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if let Some(index) = session
        .spaces
        .iter()
        .position(|value| value.is_some_and(|value| value.handle == handle.into_raw()))
    {
        if session.calibration.target().is_some_and(|target| {
            session.spaces[index].is_some_and(|space| space.logical_id == target.space_id)
        }) {
            session.calibration.revoke();
        }
        session.spaces[index] = None;
        return xr::Result::SUCCESS;
    }
    if let Some(index) = session
        .actions
        .action_spaces
        .iter()
        .position(|sp| sp.handle == handle.into_raw())
    {
        session.actions.action_spaces.remove(index);
        return xr::Result::SUCCESS;
    }
    xr::Result::ERROR_HANDLE_INVALID
}

fn evaluate_any_space(
    registry: &ActionRegistry,
    session: &SessionData,
    which: AnySpace,
    live_stage_coords: bool,
    head: Option<PoseSample>,
) -> Result<
    (
        Option<RigidTransform>,
        xr::SpaceLocationFlags,
        Option<PoseSample>,
    ),
    xr::Result,
> {
    match which {
        AnySpace::Reference(ref_space) => {
            let xf = reference_space_origin(ref_space, live_stage_coords, head)?;
            if ref_space.kind == xr::ReferenceSpaceType::VIEW {
                let flags = head
                    .map(location_flags)
                    .unwrap_or(xr::SpaceLocationFlags::EMPTY);
                Ok((xf, flags, head))
            } else {
                Ok((xf, tracked_static_flags(), None))
            }
        }
        AnySpace::Action(action_space) => {
            let sample = locate_action_space_in_stage(registry, session, action_space);
            match sample {
                Some(sample) => {
                    let xf = RigidTransform::from_pose(sample.pose)
                        .map_err(|_| xr::Result::ERROR_POSE_INVALID)?;
                    Ok((Some(xf), location_flags(sample), Some(sample)))
                }
                None => Ok((None, xr::SpaceLocationFlags::EMPTY, None)),
            }
        }
    }
}

pub(super) unsafe extern "system" fn locate_space(
    handle: xr::Space,
    base: xr::Space,
    time: xr::Time,
    output: *mut xr::SpaceLocation,
) -> xr::Result {
    if time.as_nanos() <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized writable location storage.
    let output = unsafe { &mut *output };
    if output.ty != xr::SpaceLocation::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut velocity_out: Option<&mut xr::SpaceVelocity> = None;
    let mut cursor = output.next;
    for _ in 0..32 {
        if cursor.is_null() {
            break;
        }
        // SAFETY: OpenXR `next` chain nodes start with `XrBaseOutStructure`.
        let header = unsafe { &*cursor.cast::<xr::BaseOutStructure>() };
        if header.ty == xr::SpaceVelocity::TYPE {
            // SAFETY: checked `SPACE_VELOCITY` tag guarantees writable `XrSpaceVelocity`.
            velocity_out = Some(unsafe { &mut *cursor.cast::<xr::SpaceVelocity>() });
            break;
        }
        cursor = header.next.cast();
    }

    let mut state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref mut session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let source_kind = xr_try!(resolve_any_space(session, handle));
    let base_kind = xr_try!(resolve_any_space(session, base));
    let needs_head = matches!(
        source_kind,
        AnySpace::Reference(SpaceData {
            kind: xr::ReferenceSpaceType::VIEW,
            ..
        })
    ) || matches!(
        base_kind,
        AnySpace::Reference(SpaceData {
            kind: xr::ReferenceSpaceType::VIEW,
            ..
        })
    );
    let head = if needs_head {
        xr_try!(tracking::head_pose_in_world(session, time))
    } else {
        None
    };
    let live_stage_coords = session.ipc.has_pose_source() && !session.remote_input;

    let (source_xf, source_flags, source_sample) = xr_try!(evaluate_any_space(
        &inst.actions,
        session,
        source_kind,
        live_stage_coords,
        head
    ));
    let (base_xf, base_flags, _) = xr_try!(evaluate_any_space(
        &inst.actions,
        session,
        base_kind,
        live_stage_coords,
        head
    ));

    let (Some(source_xf), Some(base_xf)) = (source_xf, base_xf) else {
        output.location_flags = xr::SpaceLocationFlags::EMPTY;
        output.pose = identity_pose([0.0; 3]);
        if let Some(vel) = velocity_out {
            vel.velocity_flags = xr::SpaceVelocityFlags::EMPTY;
            vel.linear_velocity = xr::Vector3f::default();
            vel.angular_velocity = xr::Vector3f::default();
        }
        return xr::Result::SUCCESS;
    };

    output.location_flags = source_flags & base_flags;
    let relative = xr_try!(base_xf
        .inverse()
        .and_then(|inv| inv.compose(source_xf))
        .map_err(|_| xr::Result::ERROR_POSE_INVALID));
    output.pose = xr_try!(native_pose(relative));

    if let Some(vel) = velocity_out {
        vel.velocity_flags = xr::SpaceVelocityFlags::EMPTY;
        vel.linear_velocity = xr::Vector3f::default();
        vel.angular_velocity = xr::Vector3f::default();
        if let (Some(sample), Ok(base_pose)) = (source_sample, base_xf.to_pose()) {
            if sample.validity.linear_velocity_valid {
                let lv = rotate_vec_by_quat_inv(base_pose.orientation, sample.pose.linear_velocity);
                vel.linear_velocity = xr::Vector3f {
                    x: lv[0],
                    y: lv[1],
                    z: lv[2],
                };
                vel.velocity_flags |= xr::SpaceVelocityFlags::LINEAR_VALID;
            }
            if sample.validity.angular_velocity_valid {
                let av =
                    rotate_vec_by_quat_inv(base_pose.orientation, sample.pose.angular_velocity);
                vel.angular_velocity = xr::Vector3f {
                    x: av[0],
                    y: av[1],
                    z: av[2],
                };
                vel.velocity_flags |= xr::SpaceVelocityFlags::ANGULAR_VALID;
            }
        }
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn locate_spaces(
    handle: xr::Session,
    locate_info: *const xr::SpacesLocateInfo,
    space_locations: *mut xr::SpaceLocations,
) -> xr::Result {
    if locate_info.is_null() || space_locations.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized locate input and writable output structs.
    let (info, out) = unsafe { (&*locate_info, &mut *space_locations) };
    if info.ty != xr::SpacesLocateInfo::TYPE || out.ty != xr::SpaceLocations::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if info.time.as_nanos() <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    let count = info.space_count as usize;
    if count == 0
        || info.spaces.is_null()
        || out.locations.is_null()
        || out.location_count < info.space_count
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }

    // Optional OpenXR 1.1 `XrSpaceVelocities` chained on `space_locations.next`.
    let mut velocities_out: Option<&mut xr::SpaceVelocities> = None;
    let mut cursor = out.next;
    for _ in 0..32 {
        if cursor.is_null() {
            break;
        }
        // SAFETY: OpenXR `next` chain nodes start with `XrBaseOutStructure`.
        let header = unsafe { &*cursor.cast::<xr::BaseOutStructure>() };
        if header.ty == xr::SpaceVelocities::TYPE {
            // SAFETY: checked `SPACE_VELOCITIES` tag guarantees writable `XrSpaceVelocities`.
            let v = unsafe { &mut *cursor.cast::<xr::SpaceVelocities>() };
            if v.velocities.is_null() || v.velocity_count < info.space_count {
                return xr::Result::ERROR_VALIDATION_FAILURE;
            }
            velocities_out = Some(v);
            break;
        }
        cursor = header.next.cast();
    }

    let mut state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref mut session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let base_kind = xr_try!(resolve_any_space(session, info.base_space));
    let mut source_kinds = Vec::with_capacity(count);
    let mut needs_head = matches!(
        base_kind,
        AnySpace::Reference(SpaceData {
            kind: xr::ReferenceSpaceType::VIEW,
            ..
        })
    );
    for i in 0..count {
        // SAFETY: bounded by `info.space_count`.
        let sp = unsafe { *info.spaces.add(i) };
        let kind = xr_try!(resolve_any_space(session, sp));
        if matches!(
            kind,
            AnySpace::Reference(SpaceData {
                kind: xr::ReferenceSpaceType::VIEW,
                ..
            })
        ) {
            needs_head = true;
        }
        source_kinds.push(kind);
    }

    let head = if needs_head {
        xr_try!(tracking::head_pose_in_world(session, info.time))
    } else {
        None
    };
    let live_stage_coords = session.ipc.has_pose_source() && !session.remote_input;
    let (base_xf, base_flags, _) = xr_try!(evaluate_any_space(
        &inst.actions,
        session,
        base_kind,
        live_stage_coords,
        head
    ));

    for (i, source_kind) in source_kinds.into_iter().enumerate() {
        let (source_xf, source_flags, source_sample) = xr_try!(evaluate_any_space(
            &inst.actions,
            session,
            source_kind,
            live_stage_coords,
            head
        ));
        // SAFETY: checked `out.location_count >= info.space_count`.
        let loc = unsafe { &mut *out.locations.add(i) };
        if let (Some(source_xf), Some(base_xf)) = (source_xf, base_xf) {
            loc.location_flags = source_flags & base_flags;
            let relative = xr_try!(base_xf
                .inverse()
                .and_then(|inv| inv.compose(source_xf))
                .map_err(|_| xr::Result::ERROR_POSE_INVALID));
            loc.pose = xr_try!(native_pose(relative));
            if let Some(ref mut vels) = velocities_out {
                // SAFETY: checked `v.velocity_count >= info.space_count`.
                let vel = unsafe { &mut *vels.velocities.add(i) };
                vel.velocity_flags = xr::SpaceVelocityFlags::EMPTY;
                vel.linear_velocity = xr::Vector3f::default();
                vel.angular_velocity = xr::Vector3f::default();
                if let (Some(sample), Ok(base_pose)) = (source_sample, base_xf.to_pose()) {
                    if sample.validity.linear_velocity_valid {
                        let lv = rotate_vec_by_quat_inv(
                            base_pose.orientation,
                            sample.pose.linear_velocity,
                        );
                        vel.linear_velocity = xr::Vector3f {
                            x: lv[0],
                            y: lv[1],
                            z: lv[2],
                        };
                        vel.velocity_flags |= xr::SpaceVelocityFlags::LINEAR_VALID;
                    }
                    if sample.validity.angular_velocity_valid {
                        let av = rotate_vec_by_quat_inv(
                            base_pose.orientation,
                            sample.pose.angular_velocity,
                        );
                        vel.angular_velocity = xr::Vector3f {
                            x: av[0],
                            y: av[1],
                            z: av[2],
                        };
                        vel.velocity_flags |= xr::SpaceVelocityFlags::ANGULAR_VALID;
                    }
                }
            }
        } else {
            loc.location_flags = xr::SpaceLocationFlags::EMPTY;
            loc.pose = identity_pose([0.0; 3]);
            if let Some(ref mut vels) = velocities_out {
                // SAFETY: checked `v.velocity_count >= info.space_count`.
                let vel = unsafe { &mut *vels.velocities.add(i) };
                vel.velocity_flags = xr::SpaceVelocityFlags::EMPTY;
                vel.linear_velocity = xr::Vector3f::default();
                vel.angular_velocity = xr::Vector3f::default();
            }
        }
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn locate_views(
    handle: xr::Session,
    info: *const xr::ViewLocateInfo,
    output: *mut xr::ViewState,
    capacity: u32,
    count: *mut u32,
    views: *mut xr::View,
) -> xr::Result {
    if info.is_null() || output.is_null() || count.is_null() || capacity > 0 && views.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref mut session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    session.last_view_tracking = None;
    // SAFETY: initialized locate input and output headers are valid ABI storage.
    let (info, output) = unsafe { (&*info, &mut *output) };
    if info.ty != xr::ViewLocateInfo::TYPE || output.ty != xr::ViewState::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if info.view_configuration_type != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    if info.display_time.as_nanos() <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    let base_any = xr_try!(resolve_any_space(session, info.space));
    // SAFETY: count is writable even when the caller uses a capacity query.
    unsafe {
        *count = 2;
    }
    let located = xr_try!(tracking::head_with_provenance(session, info.display_time));
    let head = located.map(|(head, _, _)| head);
    if let Some((_, _, seq)) = located {
        if seq != 0 {
            session.last_live_pose_seq = seq;
        }
    }
    let live_stage_coords = session.ipc.has_pose_source() && !session.remote_input;
    let (base_xf, _, _) = xr_try!(evaluate_any_space(
        &inst.actions,
        session,
        base_any,
        live_stage_coords,
        head
    ));

    output.view_state_flags = head.map(view_flags).unwrap_or(xr::ViewStateFlags::EMPTY);
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if capacity < 2 {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }

    let use_live_optics = session.ipc.has_pose_source()
        || session.ipc.has_frame_sink()
        || session.ipc.feedback().has_live_optics();
    let half_ipd = if use_live_optics {
        session.ipc.feedback().ipd_meters() * 0.5
    } else {
        0.032
    };

    for index in 0..2 {
        // SAFETY: capacity contains both initialized view headers.
        let view = unsafe { &mut *views.add(index) };
        if view.ty != xr::View::TYPE {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        view.pose = if let (Some(head), Some(base)) = (head, base_xf) {
            let eye = xr_try!(RigidTransform::new(
                [if index == 0 { -half_ipd } else { half_ipd }, 0.0, 0.0],
                Pose::IDENTITY.orientation
            )
            .map_err(|_| xr::Result::ERROR_POSE_INVALID));
            let relative = xr_try!(base
                .inverse()
                .and_then(|base| base.compose(RigidTransform::from_pose(head.pose)?))
                .and_then(|head| head.compose(eye))
                .map_err(|_| xr::Result::ERROR_POSE_INVALID));
            xr_try!(native_pose(relative))
        } else {
            identity_pose([0.0; 3])
        };
        view.fov = if use_live_optics {
            let f = session.ipc.feedback().eye_fov_rad(index);
            xr::Fovf {
                angle_left: f[0],
                angle_right: f[1],
                angle_up: f[2],
                angle_down: f[3],
            }
        } else {
            xr::Fovf {
                angle_left: -0.7,
                angle_right: 0.7,
                angle_up: 0.7,
                angle_down: -0.7,
            }
        };
    }

    if let AnySpace::Reference(base_space) = base_any {
        if base_space.kind == xr::ReferenceSpaceType::LOCAL
            && head.is_some_and(|h| {
                h.validity.position.is_valid() && h.validity.orientation.is_valid()
            })
        {
            session.last_view_tracking = located.and_then(|(_, tracking, _)| {
                tracking.map(|sample| (base_space.logical_id, info.display_time.as_nanos(), sample))
            });
        }
    }
    xr::Result::SUCCESS
}

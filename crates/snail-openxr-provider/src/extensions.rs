//! Phase 2 OpenXR extensions:
//! - `XR_KHR_visibility_mask`
//! - `XR_KHR_opengl_enable`
//! - `XR_FB_display_refresh_rate`

use std::ptr;

use super::*;

/// Supported Quest display refresh rates advertised by `XR_FB_display_refresh_rate`.
const SUPPORTED_REFRESH_RATES_HZ: [f32; 4] = [72.0, 80.0, 90.0, 120.0];

/// Conservative Quest 3S pancake-lens corner bevel in NDC `[-1, 1]`.
/// Keeps the central 96%+ of pixels fully visible while trimming the four
/// extreme corners that fall outside the circular optical exit pupil.
const CORNER_BEVEL: f32 = 0.18;

fn visibility_mask_geometry(
    kind: xr::VisibilityMaskTypeKHR,
) -> Option<(Vec<xr::Vector2f>, Vec<u32>)> {
    let b = 1.0 - CORNER_BEVEL;
    match kind {
        xr::VisibilityMaskTypeKHR::HIDDEN_TRIANGLE_MESH => {
            // Four corner triangles outside the inscribed octagon.
            let vertices = vec![
                // Top-left corner
                xr::Vector2f { x: -1.0, y: 1.0 },
                xr::Vector2f { x: -b, y: 1.0 },
                xr::Vector2f { x: -1.0, y: b },
                // Top-right corner
                xr::Vector2f { x: 1.0, y: 1.0 },
                xr::Vector2f { x: 1.0, y: b },
                xr::Vector2f { x: b, y: 1.0 },
                // Bottom-right corner
                xr::Vector2f { x: 1.0, y: -1.0 },
                xr::Vector2f { x: b, y: -1.0 },
                xr::Vector2f { x: 1.0, y: -b },
                // Bottom-left corner
                xr::Vector2f { x: -1.0, y: -1.0 },
                xr::Vector2f { x: -1.0, y: -b },
                xr::Vector2f { x: -b, y: -1.0 },
            ];
            let indices = (0..12_u32).collect();
            Some((vertices, indices))
        }
        xr::VisibilityMaskTypeKHR::VISIBLE_TRIANGLE_MESH => {
            // Inscribed CCW octagon triangulated as a 6-triangle fan from vertex 0.
            let vertices = vec![
                xr::Vector2f { x: -b, y: 1.0 },
                xr::Vector2f { x: -1.0, y: b },
                xr::Vector2f { x: -1.0, y: -b },
                xr::Vector2f { x: -b, y: -1.0 },
                xr::Vector2f { x: b, y: -1.0 },
                xr::Vector2f { x: 1.0, y: -b },
                xr::Vector2f { x: 1.0, y: b },
                xr::Vector2f { x: b, y: 1.0 },
            ];
            let indices = vec![
                0, 1, 2, //
                0, 2, 3, //
                0, 3, 4, //
                0, 4, 5, //
                0, 5, 6, //
                0, 6, 7, //
            ];
            Some((vertices, indices))
        }
        xr::VisibilityMaskTypeKHR::LINE_LOOP => {
            let vertices = vec![
                xr::Vector2f { x: -b, y: 1.0 },
                xr::Vector2f { x: -1.0, y: b },
                xr::Vector2f { x: -1.0, y: -b },
                xr::Vector2f { x: -b, y: -1.0 },
                xr::Vector2f { x: b, y: -1.0 },
                xr::Vector2f { x: 1.0, y: -b },
                xr::Vector2f { x: 1.0, y: b },
                xr::Vector2f { x: b, y: 1.0 },
            ];
            let indices = (0..8_u32).collect();
            Some((vertices, indices))
        }
        _ => None,
    }
}

pub(super) unsafe extern "system" fn get_visibility_mask(
    handle: xr::Session,
    view_configuration_type: xr::ViewConfigurationType,
    view_index: u32,
    visibility_mask_type: xr::VisibilityMaskTypeKHR,
    visibility_mask: *mut xr::VisibilityMaskKHR,
) -> xr::Result {
    if visibility_mask.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller owns writable `XrVisibilityMaskKHR` for this call.
    let mask = unsafe { &mut *visibility_mask };
    if mask.ty != xr::VisibilityMaskKHR::TYPE || !mask.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    if !state.instance.as_ref().is_some_and(|i| i.visibility_mask) {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    xr_try!(state.session(handle));
    if view_configuration_type != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    if view_index >= 2 {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let Some((vertices, indices)) = visibility_mask_geometry(visibility_mask_type) else {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    };

    let req_v = vertices.len() as u32;
    let req_i = indices.len() as u32;
    mask.vertex_count_output = req_v;
    mask.index_count_output = req_i;

    // Two-call idiom: capacity == 0 queries required sizes without writing buffers.
    if mask.vertex_capacity_input == 0 && mask.index_capacity_input == 0 {
        return xr::Result::SUCCESS;
    }
    if mask.vertex_capacity_input < req_v || mask.index_capacity_input < req_i {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    if mask.vertices.is_null() || mask.indices.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: capacities were validated against `vertices.len()` and `indices.len()`.
    unsafe {
        ptr::copy_nonoverlapping(vertices.as_ptr(), mask.vertices, vertices.len());
        ptr::copy_nonoverlapping(indices.as_ptr(), mask.indices, indices.len());
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn opengl_graphics_requirements(
    instance: xr::Instance,
    id: xr::SystemId,
    output: *mut xr::GraphicsRequirementsOpenGLKHR,
) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let data = xr_try!(state.instance_mut(instance));
    if !data.opengl {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    // SAFETY: caller provides writable `XrGraphicsRequirementsOpenGLKHR`.
    let output = unsafe { &mut *output };
    if output.ty != xr::GraphicsRequirementsOpenGLKHR::TYPE || !output.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    output.min_api_version_supported = xr::Version::new(4, 3, 0);
    output.max_api_version_supported = xr::Version::new(4, 6, 0);
    data.opengl_requirements = true;
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn enumerate_display_refresh_rates(
    handle: xr::Session,
    capacity: u32,
    count: *mut u32,
    rates: *mut f32,
) -> xr::Result {
    let mut state = xr_try!(locked());
    if !state
        .instance
        .as_ref()
        .is_some_and(|i| i.display_refresh_rate)
    {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    let session = xr_try!(state.session(handle));
    let active_hz = session.ipc.feedback().active_refresh_hz();
    let mut supported = SUPPORTED_REFRESH_RATES_HZ.to_vec();
    if active_hz.is_finite()
        && active_hz >= 30.0
        && !supported.iter().any(|&r| (r - active_hz).abs() < 0.5)
    {
        supported.push(active_hz);
        supported.sort_by(f32::total_cmp);
    }
    // SAFETY: forwarded count/capacity validated by `enumerate`.
    unsafe { enumerate(&supported, capacity, count, rates) }
}

pub(super) unsafe extern "system" fn get_display_refresh_rate(
    handle: xr::Session,
    display_refresh_rate: *mut f32,
) -> xr::Result {
    if display_refresh_rate.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    if !state
        .instance
        .as_ref()
        .is_some_and(|i| i.display_refresh_rate)
    {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    let session = xr_try!(state.session(handle));
    let hz = session.ipc.feedback().active_refresh_hz();
    // SAFETY: checked writable float pointer owned by caller.
    unsafe {
        *display_refresh_rate = hz;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn request_display_refresh_rate(
    handle: xr::Session,
    display_refresh_rate: f32,
) -> xr::Result {
    if !display_refresh_rate.is_finite() || display_refresh_rate < 0.0 {
        return xr::Result::ERROR_DISPLAY_REFRESH_RATE_UNSUPPORTED_FB;
    }
    let mut state = xr_try!(locked());
    if !state
        .instance
        .as_ref()
        .is_some_and(|i| i.display_refresh_rate)
    {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    let (session_id, current_hz) = {
        let session = xr_try!(state.session(handle));
        (session.handle, session.ipc.feedback().active_refresh_hz())
    };
    // `0.0` indicates no application preference per XR_FB_display_refresh_rate.
    if display_refresh_rate == 0.0 {
        return xr::Result::SUCCESS;
    }
    let matched = SUPPORTED_REFRESH_RATES_HZ
        .iter()
        .copied()
        .find(|&r| (r - display_refresh_rate).abs() < 0.5)
        .or_else(|| ((current_hz - display_refresh_rate).abs() < 0.5).then_some(current_hz));
    let Some(target_hz) = matched else {
        return xr::Result::ERROR_DISPLAY_REFRESH_RATE_UNSUPPORTED_FB;
    };
    if (target_hz - current_hz).abs() >= 0.25 {
        {
            let session = xr_try!(state.session(handle));
            session.ipc.feedback().set_local_refresh_hz(target_hz);
            session.last_reported_refresh_hz = target_hz;
        }
        let _ = state.push_display_refresh_rate_changed(session_id, current_hz, target_hz);
    }
    xr::Result::SUCCESS
}

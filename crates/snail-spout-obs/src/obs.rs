//! Hand-written libobs FFI: only what the source uses (OBS 28 or newer).
//!
//! Values and offsets match libobs' headers; `check/obs_abi_check.c` asserts
//! the same numbers against the installed headers when the plugin is built.

use std::ffi::{c_char, c_int, c_void};
use std::mem::offset_of;

macro_rules! opaque {
    ($($name:ident),*) => {
        $(#[repr(C)] pub struct $name { _private: [u8; 0] })*
    };
}
opaque!(
    ObsData,
    ObsSource,
    ObsProperties,
    ObsProperty,
    GsEffect,
    GsEparam,
    GsTexture
);

pub const LOG_WARNING: c_int = 200;
pub const LOG_INFO: c_int = 300;

pub const OBS_SOURCE_TYPE_INPUT: u32 = 0;
pub const OBS_SOURCE_VIDEO: u32 = 1 << 0;
pub const OBS_SOURCE_CUSTOM_DRAW: u32 = 1 << 3;
pub const OBS_SOURCE_DO_NOT_DUPLICATE: u32 = 1 << 7;
pub const OBS_ICON_TYPE_GAME_CAPTURE: u32 = 8;
pub const OBS_TEXT_DEFAULT: u32 = 0;
pub const OBS_TEXT_INFO: u32 = 3;
pub const OBS_COMBO_TYPE_LIST: u32 = 2;
pub const OBS_COMBO_FORMAT_INT: u32 = 1;
pub const OBS_EFFECT_DEFAULT: u32 = 0;
pub const GS_RGBA: u32 = 3;
pub const GS_DYNAMIC: u32 = 1 << 1;

type DataCb = unsafe extern "C" fn(*mut c_void);

/// `struct obs_source_info` up to `icon_type`. `obs_register_source_s`
/// takes the size, so the later fields stay zero.
#[repr(C)]
pub struct ObsSourceInfo {
    pub id: *const c_char,
    pub kind: u32,
    pub output_flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut ObsData, *mut ObsSource) -> *mut c_void>,
    pub destroy: Option<DataCb>,
    pub get_width: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_height: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_defaults: Option<unsafe extern "C" fn(*mut ObsData)>,
    pub get_properties: Option<unsafe extern "C" fn(*mut c_void) -> *mut ObsProperties>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut ObsData)>,
    pub activate: Option<DataCb>,
    pub deactivate: Option<DataCb>,
    pub show: Option<DataCb>,
    pub hide: Option<DataCb>,
    pub video_tick: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    pub video_render: Option<unsafe extern "C" fn(*mut c_void, *mut GsEffect)>,
    /// `filter_video` … `audio_mix`: 20 pointers this source leaves empty.
    pub unused: [*const c_void; 20],
    pub icon_type: u32,
    /// Explicit tail padding so `obs_register_source_s` never reads uninitialized bytes.
    pub _pad: u32,
}

const _: () = {
    assert!(offset_of!(ObsSourceInfo, get_name) == 16);
    assert!(offset_of!(ObsSourceInfo, hide) == 104);
    assert!(offset_of!(ObsSourceInfo, video_render) == 120);
    assert!(offset_of!(ObsSourceInfo, icon_type) == 288);
};

unsafe extern "C" {
    pub fn blog(log_level: c_int, format: *const c_char, ...);
    pub fn obs_register_source_s(info: *const ObsSourceInfo, size: usize);
    pub fn obs_get_locale() -> *const c_char;
    pub fn obs_get_frame_interval_ns() -> u64;

    pub fn obs_data_get_string(data: *mut ObsData, name: *const c_char) -> *const c_char;
    pub fn obs_data_get_int(data: *mut ObsData, name: *const c_char) -> i64;
    pub fn obs_data_get_bool(data: *mut ObsData, name: *const c_char) -> bool;
    pub fn obs_data_set_default_string(data: *mut ObsData, name: *const c_char, val: *const c_char);
    pub fn obs_data_set_default_int(data: *mut ObsData, name: *const c_char, val: i64);
    pub fn obs_data_set_default_bool(data: *mut ObsData, name: *const c_char, val: bool);

    pub fn obs_properties_create() -> *mut ObsProperties;
    pub fn obs_properties_add_text(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: u32,
    ) -> *mut ObsProperty;
    pub fn obs_properties_add_bool(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
    ) -> *mut ObsProperty;
    pub fn obs_properties_add_list(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: u32,
        format: u32,
    ) -> *mut ObsProperty;
    pub fn obs_property_list_add_int(
        prop: *mut ObsProperty,
        name: *const c_char,
        val: i64,
    ) -> usize;
    pub fn obs_property_set_long_description(prop: *mut ObsProperty, text: *const c_char);

    pub fn obs_enter_graphics();
    pub fn obs_leave_graphics();
    pub fn obs_get_base_effect(effect: u32) -> *mut GsEffect;
    pub fn gs_texture_create(
        width: u32,
        height: u32,
        color_format: u32,
        levels: u32,
        data: *const *const u8,
        flags: u32,
    ) -> *mut GsTexture;
    pub fn gs_texture_destroy(tex: *mut GsTexture);
    pub fn gs_texture_set_image(tex: *mut GsTexture, data: *const u8, linesize: u32, invert: bool);
    pub fn gs_effect_get_param_by_name(
        effect: *const GsEffect,
        name: *const c_char,
    ) -> *mut GsEparam;
    pub fn gs_effect_set_texture(param: *mut GsEparam, val: *mut GsTexture);
    pub fn gs_effect_loop(effect: *mut GsEffect, name: *const c_char) -> bool;
    pub fn gs_draw_sprite(tex: *mut GsTexture, flip: u32, width: u32, height: u32);
}

/// Writes `text` to the OBS log, prefixed.
pub fn log(level: c_int, text: &str) {
    let line = format!("[snailxr-spout] {text}").replace('\0', " ");
    if let Ok(line) = std::ffi::CString::new(line) {
        // SAFETY: a "%s" format with one NUL-terminated string.
        unsafe { blog(level, c"%s".as_ptr(), line.as_ptr()) };
    }
}

/// OBS's locale, such as `es-ES`.
pub fn locale() -> String {
    // SAFETY: libobs returns a NUL-terminated string it owns, or NULL.
    unsafe { c_str(obs_get_locale()) }
}

/// Copies a C string (NULL gives "").
///
/// # Safety
/// `p` is NULL or points at a NUL-terminated string.
pub unsafe fn c_str(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's promise.
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_string_lossy()
            .into_owned()
    }
}

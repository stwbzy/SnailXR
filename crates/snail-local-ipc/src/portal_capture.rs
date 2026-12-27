//! Zero-root desktop capture fallback via `org.freedesktop.portal.ScreenCast`
//! (D-Bus session bus) and PipeWire (`SPA_DATA_DmaBuf` preferred, with
//! `SPA_DATA_MemFd` / `SPA_DATA_MemPtr` SHM fallback).
//!
//! Both `libdbus-1.so.3` and `libpipewire-0.3.so.0` are loaded lazily at
//! runtime via `dlopen` with self-contained C ABI definitions, so building
//! SnailXR never requires `libpipewire-dev` or `libdbus-dev` headers and
//! minimal Linux installations without PipeWire still link and run cleanly.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::capture_ipc::{
    BufferInfo, BufferKind, CaptureFrame, OutputInfo, FRAME_FLAG_CONTENT_CHANGED,
};

// ---------------------------------------------------------------------------
// DRM & SPA / PipeWire ABI constants (verified against PipeWire 0.3 / SPA 0.2)
// ---------------------------------------------------------------------------

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const SPA_DATA_MEM_PTR: u32 = 1;
pub const SPA_DATA_MEM_FD: u32 = 2;
pub const SPA_DATA_DMA_BUF: u32 = 3;

pub const SPA_CHUNK_FLAG_CORRUPTED: u32 = 1;

pub const SPA_DIRECTION_INPUT: u32 = 0;

pub const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1 << 0;
pub const PW_STREAM_FLAG_MAP_BUFFERS: u32 = 1 << 2;

pub const PW_STREAM_STATE_ERROR: c_int = -1;
pub const PW_STREAM_STATE_UNCONNECTED: c_int = 0;
pub const PW_STREAM_STATE_CONNECTING: c_int = 1;
pub const PW_STREAM_STATE_PAUSED: c_int = 2;
pub const PW_STREAM_STATE_STREAMING: c_int = 3;

pub const SPA_PARAM_ENUM_FORMAT: u32 = 3;
pub const SPA_PARAM_FORMAT: u32 = 4;
pub const SPA_PARAM_BUFFERS: u32 = 5;
pub const SPA_PARAM_META: u32 = 6;

pub const SPA_TYPE_ID: u32 = 3;
pub const SPA_TYPE_INT: u32 = 4;
pub const SPA_TYPE_LONG: u32 = 5;
pub const SPA_TYPE_RECTANGLE: u32 = 10;
pub const SPA_TYPE_FRACTION: u32 = 11;
pub const SPA_TYPE_ARRAY: u32 = 13;
pub const SPA_TYPE_OBJECT: u32 = 15;
pub const SPA_TYPE_CHOICE: u32 = 19;

pub const SPA_TYPE_OBJECT_FORMAT: u32 = 0x40003;
pub const SPA_TYPE_OBJECT_PARAM_BUFFERS: u32 = 0x40004;
pub const SPA_TYPE_OBJECT_PARAM_META: u32 = 0x40005;

pub const SPA_CHOICE_NONE: u32 = 0;
pub const SPA_CHOICE_RANGE: u32 = 1;
pub const SPA_CHOICE_ENUM: u32 = 3;

pub const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
pub const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
pub const SPA_FORMAT_VIDEO_FORMAT: u32 = 0x20001;
pub const SPA_FORMAT_VIDEO_MODIFIER: u32 = 0x20002;
pub const SPA_FORMAT_VIDEO_SIZE: u32 = 0x20003;
pub const SPA_FORMAT_VIDEO_FRAMERATE: u32 = 0x20004;

pub const SPA_MEDIA_TYPE_VIDEO: u32 = 2;
pub const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;

pub const SPA_VIDEO_FORMAT_RGBX: u32 = 7;
pub const SPA_VIDEO_FORMAT_BGRX: u32 = 8;
pub const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
pub const SPA_VIDEO_FORMAT_BGRA: u32 = 12;
pub const SPA_VIDEO_FORMAT_XRGB_210LE: u32 = 80;
pub const SPA_VIDEO_FORMAT_XBGR_210LE: u32 = 81;
pub const SPA_VIDEO_FORMAT_ARGB_210LE: u32 = 84;
pub const SPA_VIDEO_FORMAT_ABGR_210LE: u32 = 85;

pub const SPA_PARAM_BUFFERS_BUFFERS: u32 = 1;
pub const SPA_PARAM_BUFFERS_BLOCKS: u32 = 2;
pub const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;

pub const SPA_PARAM_META_TYPE: u32 = 1;
pub const SPA_PARAM_META_SIZE: u32 = 2;

pub const SPA_META_HEADER: u32 = 1;
pub const SPA_META_VIDEO_CROP: u32 = 2;

pub const SPA_POD_PROP_FLAG_MANDATORY: u32 = 1 << 3;
pub const SPA_POD_PROP_FLAG_DONT_FIXATE: u32 = 1 << 4;

const PW_VERSION_STREAM_EVENTS: u32 = 2;
const PORTAL_DMABUF_CACHE_LIMIT: usize = 8;
const PORTAL_EVENT_QUEUE_LIMIT: usize = 64;

const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}

/// Maps a SPA raw video format ID to the corresponding Linux DRM fourcc.
pub const fn spa_video_format_to_drm_fourcc(spa_format: u32) -> Option<u32> {
    Some(match spa_format {
        SPA_VIDEO_FORMAT_BGRX => fourcc(b"XR24"),
        SPA_VIDEO_FORMAT_BGRA => fourcc(b"AR24"),
        SPA_VIDEO_FORMAT_RGBX => fourcc(b"XB24"),
        SPA_VIDEO_FORMAT_RGBA => fourcc(b"AB24"),
        SPA_VIDEO_FORMAT_XRGB_210LE => fourcc(b"XR30"),
        SPA_VIDEO_FORMAT_ARGB_210LE => fourcc(b"AR30"),
        SPA_VIDEO_FORMAT_XBGR_210LE => fourcc(b"XB30"),
        SPA_VIDEO_FORMAT_ABGR_210LE => fourcc(b"AB30"),
        _ => return None,
    })
}

/// Maps a Linux DRM fourcc back to the SPA raw video format ID.
pub const fn drm_fourcc_to_spa_video_format(drm_fourcc: u32) -> Option<u32> {
    Some(match drm_fourcc {
        x if x == fourcc(b"XR24") => SPA_VIDEO_FORMAT_BGRX,
        x if x == fourcc(b"AR24") => SPA_VIDEO_FORMAT_BGRA,
        x if x == fourcc(b"XB24") => SPA_VIDEO_FORMAT_RGBX,
        x if x == fourcc(b"AB24") => SPA_VIDEO_FORMAT_RGBA,
        x if x == fourcc(b"XR30") => SPA_VIDEO_FORMAT_XRGB_210LE,
        x if x == fourcc(b"AR30") => SPA_VIDEO_FORMAT_ARGB_210LE,
        x if x == fourcc(b"XB30") => SPA_VIDEO_FORMAT_XBGR_210LE,
        x if x == fourcc(b"AB30") => SPA_VIDEO_FORMAT_ABGR_210LE,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Public portal stream metadata & frame types
// ---------------------------------------------------------------------------

/// One PipeWire stream returned by `org.freedesktop.portal.ScreenCast.Start`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortalStreamInfo {
    pub node_id: u32,
    pub width: u32,
    pub height: u32,
    pub position: Option<(i32, i32)>,
    pub name: String,
}

impl PortalStreamInfo {
    /// Converts portal stream metadata into Canal C's [`OutputInfo`] so
    /// `DesktopCapture` and `LayerEncoder` treat it identically to KMS outputs.
    pub fn to_output_info(&self, refresh_millihz: u32) -> OutputInfo {
        let name = if self.name.is_empty() {
            format!("PipeWire-{}", self.node_id)
        } else {
            self.name.clone()
        };
        OutputInfo {
            crtc_id: self.node_id.max(1),
            name,
            active: self.width > 0 && self.height > 0,
            width: self.width.max(1),
            height: self.height.max(1),
            refresh_millihz: if refresh_millihz > 0 {
                refresh_millihz
            } else {
                60_000
            },
        }
    }
}

/// Parsed results from `org.freedesktop.portal.ScreenCast.Start`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortalStartReply {
    pub streams: Vec<PortalStreamInfo>,
    pub restore_token: Option<String>,
}

/// Computes the expected xdg-desktop-portal `Request` D-Bus object path from
/// the caller's unique bus name (e.g. `:1.42`) and `handle_token`.
pub fn portal_request_path(unique_bus_name: &str, handle_token: &str) -> Result<String, String> {
    let trimmed = unique_bus_name.trim();
    if trimmed.is_empty() || handle_token.is_empty() {
        return Err("empty D-Bus unique name or handle token".to_owned());
    }
    let sender = trimmed.trim_start_matches(':').replace('.', "_");
    if sender.is_empty()
        || !sender
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(format!("invalid D-Bus unique name: {unique_bus_name}"));
    }
    if !handle_token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(format!("invalid portal handle token: {handle_token}"));
    }
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{handle_token}"
    ))
}

/// Parses a structured stream entry returned by `ScreenCast.Start` (`(ua{sv})`).
pub fn build_portal_stream_info(
    node_id: u32,
    size: Option<(i32, i32)>,
    position: Option<(i32, i32)>,
    connector_id: Option<&str>,
) -> Result<PortalStreamInfo, String> {
    if node_id == 0 {
        return Err("portal ScreenCast returned stream with node_id 0".to_owned());
    }
    let (width, height) = match size {
        Some((w, h)) if w > 0 && h > 0 => (w as u32, h as u32),
        _ => (1_920, 1_080),
    };
    let name = connector_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("PipeWire-{node_id}"));
    Ok(PortalStreamInfo {
        node_id,
        width,
        height,
        position,
        name,
    })
}

/// CPU-mapped SHM desktop frame delivered when the compositor only offers
/// `SPA_DATA_MemFd` or `SPA_DATA_MemPtr` instead of `SPA_DATA_DmaBuf`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortalShmFrame {
    pub sequence: u64,
    pub crtc_id: u32,
    pub width: u32,
    pub height: u32,
    pub drm_format: u32,
    pub stride: u32,
    pub crop: [u32; 4],
    pub pixels: Vec<u8>,
}

/// Events emitted asynchronously by [`PortalCaptureHandle`] to `DesktopCapture`.
#[derive(Debug)]
pub enum PortalCaptureEvent {
    /// Portal session opened and streams discovered (or stream format resized).
    Ready {
        outputs: Vec<OutputInfo>,
        restore_token: Option<String>,
    },
    /// New PipeWire DMA-BUF buffer to import once into Vulkan.
    RegisterDmaBuf { info: BufferInfo, fd: OwnedFd },
    /// Previously registered PipeWire DMA-BUF buffer was evicted or removed.
    UnregisterDmaBuf { buffer_id: u64 },
    /// Frame referencing an already-registered DMA-BUF buffer.
    DmaBufFrame(CaptureFrame),
    /// Frame carrying CPU/SHM pixels (compositor does not offer DMA-BUF).
    ShmFrame(PortalShmFrame),
    /// Non-fatal or terminal error text from D-Bus or PipeWire.
    Error(String),
    /// The PipeWire stream or portal session closed cleanly.
    Closed,
}

/// Configuration for starting a portal + PipeWire desktop capture session.
#[derive(Clone, Debug, Default)]
pub struct PortalCaptureConfig {
    pub max_fps: u16,
    pub restore_token: Option<String>,
    /// DRM modifiers the GPU can import as `SAMPLED_IMAGE` (for `XR24`/`AR24`).
    pub supported_modifiers: Vec<u64>,
}

// ---------------------------------------------------------------------------
// Pure-Rust SPA POD builder & parser (zero compile-time PipeWire headers)
// ---------------------------------------------------------------------------

/// 8-byte-aligned binary SPA POD builder.
#[derive(Clone, Debug, Default)]
pub struct SpaPodBuilder {
    bytes: Vec<u8>,
}

impl SpaPodBuilder {
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(512),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn push_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_ne_bytes());
    }

    fn push_i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_ne_bytes());
    }

    fn push_i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_ne_bytes());
    }

    fn pad_to_8(&mut self) {
        while !self.bytes.len().is_multiple_of(8) {
            self.bytes.push(0);
        }
    }

    fn start_object(&mut self, obj_type: u32, obj_id: u32) -> usize {
        let start = self.bytes.len();
        self.push_u32(0); // body size placeholder
        self.push_u32(SPA_TYPE_OBJECT);
        self.push_u32(obj_type);
        self.push_u32(obj_id);
        start
    }

    fn finish_object(&mut self, start: usize) {
        let body_size = (self.bytes.len() - start - 8) as u32;
        self.bytes[start..start + 4].copy_from_slice(&body_size.to_ne_bytes());
        self.pad_to_8();
    }

    fn prop_id(&mut self, key: u32, flags: u32, id: u32) {
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_ID);
        self.push_u32(id);
        self.pad_to_8();
    }

    fn prop_int(&mut self, key: u32, flags: u32, value: i32) {
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_INT);
        self.push_i32(value);
        self.pad_to_8();
    }

    fn prop_long(&mut self, key: u32, flags: u32, value: i64) {
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_LONG);
        self.push_i64(value);
        self.pad_to_8();
    }

    fn prop_choice_enum_id(&mut self, key: u32, flags: u32, values: &[u32]) {
        if values.is_empty() {
            return;
        }
        // Choice body: type(4) + flags(4) + child.size(4) + child.type(4) + values(4*n)
        // PipeWire convention: first element is default, followed by all alternatives.
        let count = values.len() + 1;
        let body_size = (16 + count * 4) as u32;
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(body_size);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_ENUM);
        self.push_u32(0);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_ID);
        self.push_u32(values[0]);
        for &v in values {
            self.push_u32(v);
        }
        self.pad_to_8();
    }

    fn prop_choice_enum_long(&mut self, key: u32, flags: u32, values: &[i64]) {
        if values.is_empty() {
            return;
        }
        let count = values.len() + 1;
        let body_size = (16 + count * 8) as u32;
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(body_size);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_ENUM);
        self.push_u32(0);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_LONG);
        self.push_i64(values[0]);
        for &v in values {
            self.push_i64(v);
        }
        self.pad_to_8();
    }

    fn prop_choice_range_int(&mut self, key: u32, flags: u32, def: i32, min: i32, max: i32) {
        let body_size = (16 + 3 * 4) as u32;
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(body_size);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_INT);
        self.push_i32(def);
        self.push_i32(min);
        self.push_i32(max);
        self.pad_to_8();
    }

    fn prop_choice_range_rect(
        &mut self,
        key: u32,
        flags: u32,
        def: (u32, u32),
        min: (u32, u32),
        max: (u32, u32),
    ) {
        let body_size = (16 + 3 * 8) as u32;
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(body_size);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_RECTANGLE);
        for (w, h) in [def, min, max] {
            self.push_u32(w);
            self.push_u32(h);
        }
        self.pad_to_8();
    }

    fn prop_choice_range_frac(
        &mut self,
        key: u32,
        flags: u32,
        def: (u32, u32),
        min: (u32, u32),
        max: (u32, u32),
    ) {
        let body_size = (16 + 3 * 8) as u32;
        self.push_u32(key);
        self.push_u32(flags);
        self.push_u32(body_size);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_FRACTION);
        for (num, den) in [def, min, max] {
            self.push_u32(num);
            self.push_u32(den);
        }
        self.pad_to_8();
    }
}

/// Builds a `SPA_PARAM_EnumFormat` POD for PipeWire video capture.
/// When `modifiers` is `Some`, includes `SPA_FORMAT_VIDEO_modifier` for DMA-BUF
/// negotiation; when `None`, omits the modifier property for SHM fallback.
pub fn build_video_enum_format_pod(
    formats: &[u32],
    modifiers: Option<&[u64]>,
    dont_fixate: bool,
    max_fps: u32,
) -> Vec<u8> {
    let mut b = SpaPodBuilder::new();
    let start = b.start_object(SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_ENUM_FORMAT);
    b.prop_id(SPA_FORMAT_MEDIA_TYPE, 0, SPA_MEDIA_TYPE_VIDEO);
    b.prop_id(SPA_FORMAT_MEDIA_SUBTYPE, 0, SPA_MEDIA_SUBTYPE_RAW);
    if formats.len() == 1 {
        b.prop_id(SPA_FORMAT_VIDEO_FORMAT, 0, formats[0]);
    } else {
        b.prop_choice_enum_id(SPA_FORMAT_VIDEO_FORMAT, 0, formats);
    }
    if let Some(mods) = modifiers {
        let mut flags = SPA_POD_PROP_FLAG_MANDATORY;
        if dont_fixate {
            flags |= SPA_POD_PROP_FLAG_DONT_FIXATE;
        }
        if mods.len() == 1 && !dont_fixate {
            b.prop_long(SPA_FORMAT_VIDEO_MODIFIER, flags, mods[0] as i64);
        } else {
            let as_i64: Vec<i64> = mods.iter().map(|&m| m as i64).collect();
            b.prop_choice_enum_long(SPA_FORMAT_VIDEO_MODIFIER, flags, &as_i64);
        }
    }
    b.prop_choice_range_rect(
        SPA_FORMAT_VIDEO_SIZE,
        0,
        (1_920, 1_080),
        (1, 1),
        (8_192, 8_192),
    );
    let target_fps = if max_fps > 0 { max_fps.min(360) } else { 60 };
    b.prop_choice_range_frac(
        SPA_FORMAT_VIDEO_FRAMERATE,
        0,
        (target_fps, 1),
        (0, 1),
        (360, 1),
    );
    b.finish_object(start);
    b.into_bytes()
}

/// Builds a `SPA_PARAM_Buffers` POD requesting DMA-BUF (when `allow_dmabuf`)
/// plus MemFd/MemPtr SHM fallback buffers.
pub fn build_buffers_param_pod(allow_dmabuf: bool) -> Vec<u8> {
    let mut b = SpaPodBuilder::new();
    let start = b.start_object(SPA_TYPE_OBJECT_PARAM_BUFFERS, SPA_PARAM_BUFFERS);
    let mut data_types = (1_i32 << SPA_DATA_MEM_FD) | (1_i32 << SPA_DATA_MEM_PTR);
    if allow_dmabuf {
        data_types |= 1_i32 << SPA_DATA_DMA_BUF;
    }
    b.prop_choice_range_int(SPA_PARAM_BUFFERS_BUFFERS, 0, 4, 2, 16);
    b.prop_choice_range_int(SPA_PARAM_BUFFERS_BLOCKS, 0, 1, 1, 4);
    b.prop_int(SPA_PARAM_BUFFERS_DATA_TYPE, 0, data_types);
    b.finish_object(start);
    b.into_bytes()
}

/// Builds a `SPA_PARAM_Meta` POD requesting a specific SPA metadata type.
pub fn build_meta_param_pod(meta_type: u32, size: i32) -> Vec<u8> {
    let mut b = SpaPodBuilder::new();
    let start = b.start_object(SPA_TYPE_OBJECT_PARAM_META, SPA_PARAM_META);
    b.prop_id(SPA_PARAM_META_TYPE, 0, meta_type);
    b.prop_int(SPA_PARAM_META_SIZE, 0, size);
    b.finish_object(start);
    b.into_bytes()
}

/// Negotiated PipeWire video format parsed from a `SPA_PARAM_Format` POD.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedSpaVideoFormat {
    pub spa_format: u32,
    pub drm_format: u32,
    pub width: u32,
    pub height: u32,
    pub modifier: Option<u64>,
    pub modifier_dont_fixate: bool,
    pub candidate_modifiers: Vec<u64>,
    pub framerate_num: u32,
    pub framerate_den: u32,
}

impl ParsedSpaVideoFormat {
    pub fn refresh_millihz(&self) -> u32 {
        if self.framerate_num > 0 && self.framerate_den > 0 {
            let mhz =
                (u64::from(self.framerate_num) * 1_000) / u64::from(self.framerate_den.max(1));
            u32::try_from(mhz.clamp(1_000, 500_000)).unwrap_or(60_000)
        } else {
            60_000
        }
    }
}

fn read_u32_ne(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_ne_bytes(slice))
}

fn read_i64_ne(bytes: &[u8], off: usize) -> Option<i64> {
    let slice: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
    Some(i64::from_ne_bytes(slice))
}

/// Parses a `SPA_PARAM_Format` (`SPA_TYPE_OBJECT_Format`) binary POD.
pub fn parse_spa_video_format_pod(bytes: &[u8]) -> Result<ParsedSpaVideoFormat, String> {
    if bytes.len() < 16 {
        return Err("SPA POD too short for object header".to_owned());
    }
    let body_size = read_u32_ne(bytes, 0).ok_or("missing pod size")? as usize;
    let pod_type = read_u32_ne(bytes, 4).ok_or("missing pod type")?;
    if pod_type != SPA_TYPE_OBJECT {
        return Err(format!("expected SPA_TYPE_Object, got {pod_type}"));
    }
    if 8 + body_size > bytes.len() {
        return Err("SPA POD object size exceeds buffer".to_owned());
    }
    let obj_type = read_u32_ne(bytes, 8).ok_or("missing object type")?;
    if obj_type != SPA_TYPE_OBJECT_FORMAT {
        return Err(format!(
            "expected SPA_TYPE_OBJECT_Format ({SPA_TYPE_OBJECT_FORMAT}), got {obj_type}"
        ));
    }

    let mut media_type = None;
    let mut media_subtype = None;
    let mut spa_format = None;
    let mut size = None;
    let mut modifier = None;
    let mut modifier_dont_fixate = false;
    let mut candidate_modifiers = Vec::new();
    let mut framerate = (60_u32, 1_u32);

    let end = 8 + body_size;
    let mut off = 16;
    while off + 16 <= end {
        let key = read_u32_ne(bytes, off).ok_or("truncated prop key")?;
        let flags = read_u32_ne(bytes, off + 4).ok_or("truncated prop flags")?;
        let val_size = read_u32_ne(bytes, off + 8).ok_or("truncated prop val size")? as usize;
        let val_type = read_u32_ne(bytes, off + 12).ok_or("truncated prop val type")?;
        let val_start = off + 16;
        let val_end = val_start
            .checked_add(val_size)
            .ok_or("prop val_size overflow")?;
        if val_end > end {
            return Err("SPA POD property exceeds object bounds".to_owned());
        }
        let val = &bytes[val_start..val_end];

        match key {
            SPA_FORMAT_MEDIA_TYPE => {
                media_type = parse_pod_u32_or_choice(val_type, val);
            }
            SPA_FORMAT_MEDIA_SUBTYPE => {
                media_subtype = parse_pod_u32_or_choice(val_type, val);
            }
            SPA_FORMAT_VIDEO_FORMAT => {
                spa_format = parse_pod_u32_or_choice(val_type, val);
            }
            SPA_FORMAT_VIDEO_SIZE => {
                size = parse_pod_rect_or_choice(val_type, val);
            }
            SPA_FORMAT_VIDEO_FRAMERATE => {
                if let Some(frac) = parse_pod_rect_or_choice(val_type, val) {
                    framerate = frac;
                }
            }
            SPA_FORMAT_VIDEO_MODIFIER => {
                modifier_dont_fixate = (flags & SPA_POD_PROP_FLAG_DONT_FIXATE) != 0;
                let vals = parse_pod_u64_list(val_type, val);
                if let Some(&first) = vals.first() {
                    modifier = Some(first);
                }
                candidate_modifiers = vals;
            }
            _ => {}
        }
        // Properties advance to 8-byte alignment after `val_end`.
        off = (val_end + 7) & !7;
    }

    if media_type != Some(SPA_MEDIA_TYPE_VIDEO) || media_subtype != Some(SPA_MEDIA_SUBTYPE_RAW) {
        return Err(format!(
            "unsupported SPA media type {:?}/{:?}",
            media_type, media_subtype
        ));
    }
    let spa_format = spa_format.ok_or("SPA video format missing VIDEO_format")?;
    let drm_format = spa_video_format_to_drm_fourcc(spa_format)
        .ok_or_else(|| format!("unsupported SPA video format {spa_format}"))?;
    let (width, height) = size.ok_or("SPA video format missing VIDEO_size")?;
    if width == 0 || height == 0 {
        return Err("SPA video format has zero dimensions".to_owned());
    }
    Ok(ParsedSpaVideoFormat {
        spa_format,
        drm_format,
        width,
        height,
        modifier,
        modifier_dont_fixate,
        candidate_modifiers,
        framerate_num: framerate.0,
        framerate_den: framerate.1,
    })
}

fn parse_pod_u32_or_choice(val_type: u32, val: &[u8]) -> Option<u32> {
    if val_type == SPA_TYPE_ID || val_type == SPA_TYPE_INT {
        return read_u32_ne(val, 0);
    }
    if val_type == SPA_TYPE_CHOICE && val.len() >= 20 {
        let child_size = read_u32_ne(val, 8)?;
        let child_type = read_u32_ne(val, 12)?;
        if child_size == 4 && (child_type == SPA_TYPE_ID || child_type == SPA_TYPE_INT) {
            return read_u32_ne(val, 16);
        }
    }
    None
}

fn parse_pod_rect_or_choice(val_type: u32, val: &[u8]) -> Option<(u32, u32)> {
    if (val_type == SPA_TYPE_RECTANGLE || val_type == SPA_TYPE_FRACTION) && val.len() >= 8 {
        return Some((read_u32_ne(val, 0)?, read_u32_ne(val, 4)?));
    }
    if val_type == SPA_TYPE_CHOICE && val.len() >= 24 {
        let child_size = read_u32_ne(val, 8)?;
        let child_type = read_u32_ne(val, 12)?;
        if child_size == 8 && (child_type == SPA_TYPE_RECTANGLE || child_type == SPA_TYPE_FRACTION)
        {
            return Some((read_u32_ne(val, 16)?, read_u32_ne(val, 20)?));
        }
    }
    None
}

fn parse_pod_u64_list(val_type: u32, val: &[u8]) -> Vec<u64> {
    if val_type == SPA_TYPE_LONG && val.len() >= 8 {
        return read_i64_ne(val, 0)
            .map(|v| vec![v as u64])
            .unwrap_or_default();
    }
    if val_type == SPA_TYPE_CHOICE && val.len() >= 24 {
        let Some(child_size) = read_u32_ne(val, 8) else {
            return Vec::new();
        };
        let Some(child_type) = read_u32_ne(val, 12) else {
            return Vec::new();
        };
        if child_size == 8 && child_type == SPA_TYPE_LONG {
            let mut out = Vec::new();
            let mut off = 16;
            while off + 8 <= val.len() {
                if let Some(v) = read_i64_ne(val, off) {
                    let m = v as u64;
                    if !out.contains(&m) {
                        out.push(m);
                    }
                }
                off += 8;
            }
            return out;
        }
    }
    Vec::new()
}

/// Picks the best DRM modifier from PipeWire's unfixated candidate list
/// preferring GPU-supported modifiers, falling back to `DRM_FORMAT_MOD_LINEAR`.
pub fn select_fixated_modifier(candidates: &[u64], gpu_supported: &[u64]) -> Option<u64> {
    for &cand in candidates {
        if cand != DRM_FORMAT_MOD_INVALID && gpu_supported.contains(&cand) {
            return Some(cand);
        }
    }
    if candidates.contains(&DRM_FORMAT_MOD_LINEAR) {
        return Some(DRM_FORMAT_MOD_LINEAR);
    }
    candidates
        .iter()
        .copied()
        .find(|&cand| cand != DRM_FORMAT_MOD_INVALID)
        .or_else(|| candidates.first().copied())
}

// ---------------------------------------------------------------------------
// PipeWire buffer descriptor mapping (DMA-BUF + SHM fallback)
// ---------------------------------------------------------------------------

/// Safe, testable summary of one `spa_data` plane from a PipeWire `spa_buffer`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PipeWirePlaneDesc {
    pub data_type: u32,
    pub fd: i64,
    pub map_offset: u32,
    pub max_size: u32,
    pub chunk_offset: u32,
    pub chunk_size: u32,
    pub chunk_stride: i32,
    pub chunk_flags: u32,
}

/// Result of mapping a PipeWire `spa_buffer`'s planes into either a zero-copy
/// Vulkan DMA-BUF [`BufferInfo`] or an SHM CPU copy descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PipeWireBufferMapping {
    DmaBuf {
        info: BufferInfo,
        primary_fd: RawFd,
        crop: [u32; 4],
    },
    Shm {
        data_type: u32,
        fd: Option<RawFd>,
        width: u32,
        height: u32,
        drm_format: u32,
        offset: usize,
        size: usize,
        stride: usize,
        crop: [u32; 4],
    },
}

/// Validates and maps PipeWire `spa_data` planes into [`PipeWireBufferMapping`].
pub fn map_pipewire_buffer(
    buffer_id: u64,
    format: &ParsedSpaVideoFormat,
    planes: &[PipeWirePlaneDesc],
    crop: Option<[u32; 4]>,
) -> Result<PipeWireBufferMapping, String> {
    if planes.is_empty() {
        return Err("PipeWire buffer has zero data planes".to_owned());
    }
    let first = planes[0];
    if (first.chunk_flags & SPA_CHUNK_FLAG_CORRUPTED) != 0 {
        return Err("PipeWire buffer chunk flagged CORRUPTED".to_owned());
    }
    let resolved_crop = clamp_crop(crop, format.width, format.height);

    match first.data_type {
        SPA_DATA_DMA_BUF => {
            if buffer_id == 0 {
                return Err("DMA-BUF mapping requires nonzero buffer_id".to_owned());
            }
            if first.fd < 0 || first.fd > i64::from(i32::MAX) {
                return Err(format!("invalid PipeWire DMA-BUF fd {}", first.fd));
            }
            let plane_count = planes.len().min(4);
            let mut offsets = [0_u32; 4];
            let mut pitches = [0_u32; 4];
            let mut max_size = u64::from(first.max_size);
            for (i, plane) in planes.iter().take(plane_count).enumerate() {
                if plane.data_type != SPA_DATA_DMA_BUF {
                    return Err(format!(
                        "mixed PipeWire plane types: plane 0 is DmaBuf, plane {i} is {}",
                        plane.data_type
                    ));
                }
                if (plane.chunk_flags & SPA_CHUNK_FLAG_CORRUPTED) != 0 {
                    return Err(format!("PipeWire DMA-BUF plane {i} flagged CORRUPTED"));
                }
                let stride = if plane.chunk_stride > 0 {
                    plane.chunk_stride as u32
                } else if i == 0 {
                    format.width.saturating_mul(4)
                } else {
                    return Err(format!(
                        "PipeWire DMA-BUF plane {i} has non-positive stride"
                    ));
                };
                offsets[i] = plane.chunk_offset;
                pitches[i] = stride;
                max_size = max_size.max(u64::from(plane.max_size));
            }
            let modifier = format.modifier.unwrap_or(DRM_FORMAT_MOD_LINEAR);
            let info = BufferInfo {
                buffer_id,
                kind: BufferKind::Frame,
                width: format.width,
                height: format.height,
                drm_format: format.drm_format,
                modifier,
                plane_count: plane_count as u8,
                offsets,
                pitches,
                size: max_size,
            };
            if !info.is_well_formed() {
                return Err("mapped PipeWire DMA-BUF BufferInfo is malformed".to_owned());
            }
            Ok(PipeWireBufferMapping::DmaBuf {
                info,
                primary_fd: first.fd as RawFd,
                crop: resolved_crop,
            })
        }
        SPA_DATA_MEM_FD | SPA_DATA_MEM_PTR => {
            let row_bytes = (format.width as usize)
                .checked_mul(4)
                .ok_or("SHM row bytes overflow")?;
            let stride = if first.chunk_stride > 0 {
                first.chunk_stride as usize
            } else {
                row_bytes
            };
            if stride < row_bytes {
                return Err(format!(
                    "SHM stride {stride} smaller than row width {row_bytes}"
                ));
            }
            let min_bytes = (format.height as usize)
                .checked_sub(1)
                .and_then(|h| h.checked_mul(stride))
                .and_then(|b| b.checked_add(row_bytes))
                .ok_or("SHM buffer extent overflow")?;
            let size = if first.chunk_size > 0 {
                first.chunk_size as usize
            } else {
                min_bytes
            };
            if size < min_bytes {
                return Err(format!(
                    "SHM chunk size {size} smaller than required {min_bytes}"
                ));
            }
            let offset = first.chunk_offset as usize;
            if first.max_size > 0 && offset.saturating_add(size) > first.max_size as usize {
                return Err("SHM chunk offset+size exceeds maxsize".to_owned());
            }
            let fd = if first.data_type == SPA_DATA_MEM_FD && first.fd >= 0 {
                i32::try_from(first.fd).ok()
            } else {
                None
            };
            Ok(PipeWireBufferMapping::Shm {
                data_type: first.data_type,
                fd,
                width: format.width,
                height: format.height,
                drm_format: format.drm_format,
                offset,
                size,
                stride,
                crop: resolved_crop,
            })
        }
        other => Err(format!("unsupported PipeWire spa_data type {other}")),
    }
}

fn clamp_crop(crop: Option<[u32; 4]>, width: u32, height: u32) -> [u32; 4] {
    let Some([x, y, cw, ch]) = crop else {
        return [0, 0, width, height];
    };
    if cw == 0 || ch == 0 || x >= width || y >= height {
        return [0, 0, width, height];
    }
    [x, y, cw.min(width - x), ch.min(height - y)]
}

// ---------------------------------------------------------------------------
// Runtime dynamic loader: libdbus-1.so.3 (org.freedesktop.portal.ScreenCast)
// ---------------------------------------------------------------------------

const DBUS_BUS_SESSION: c_int = 0;
const DBUS_MESSAGE_TYPE_SIGNAL: c_int = 4;
const DBUS_TYPE_BOOLEAN: c_int = b'b' as c_int;
const DBUS_TYPE_INT32: c_int = b'i' as c_int;
const DBUS_TYPE_UINT32: c_int = b'u' as c_int;
const DBUS_TYPE_STRING: c_int = b's' as c_int;
const DBUS_TYPE_OBJECT_PATH: c_int = b'o' as c_int;
const DBUS_TYPE_ARRAY: c_int = b'a' as c_int;
const DBUS_TYPE_VARIANT: c_int = b'v' as c_int;
const DBUS_TYPE_STRUCT: c_int = b'r' as c_int;
const DBUS_TYPE_DICT_ENTRY: c_int = b'e' as c_int;
const DBUS_TYPE_UNIX_FD: c_int = b'h' as c_int;

#[repr(C)]
struct DBusConnection {
    _private: [u8; 0],
}

#[repr(C)]
struct DBusMessage {
    _private: [u8; 0],
}

/// Exact ABI layout of `DBusError` (32 bytes on 64-bit Linux).
#[repr(C)]
struct DBusError {
    name: *const c_char,
    message: *const c_char,
    dummy: u32,
    _pad: u32,
    padding1: *mut c_void,
}

impl Default for DBusError {
    fn default() -> Self {
        Self {
            name: ptr::null(),
            message: ptr::null(),
            dummy: 0,
            _pad: 0,
            padding1: ptr::null_mut(),
        }
    }
}

/// Exact ABI layout of `DBusMessageIter` (72 bytes on 64-bit Linux).
#[repr(C)]
struct DBusMessageIter {
    dummy1: *mut c_void,
    dummy2: *mut c_void,
    dummy3: u32,
    dummy4: c_int,
    dummy5: c_int,
    dummy6: c_int,
    dummy7: c_int,
    dummy8: c_int,
    dummy9: c_int,
    dummy10: c_int,
    dummy11: c_int,
    pad1: c_int,
    pad2: *mut c_void,
    pad3: *mut c_void,
}

impl Default for DBusMessageIter {
    fn default() -> Self {
        // SAFETY: all-zero is a valid uninitialized `DBusMessageIter` before
        // `dbus_message_iter_init*`.
        unsafe { std::mem::zeroed() }
    }
}

struct DbusLib {
    _handle: *mut c_void,
    error_init: unsafe extern "C" fn(*mut DBusError),
    error_free: unsafe extern "C" fn(*mut DBusError),
    error_is_set: unsafe extern "C" fn(*const DBusError) -> u32,
    bus_get_private: unsafe extern "C" fn(c_int, *mut DBusError) -> *mut DBusConnection,
    bus_get_unique_name: unsafe extern "C" fn(*mut DBusConnection) -> *const c_char,
    bus_add_match: unsafe extern "C" fn(*mut DBusConnection, *const c_char, *mut DBusError),
    bus_remove_match: unsafe extern "C" fn(*mut DBusConnection, *const c_char, *mut DBusError),
    connection_set_exit_on_disconnect: unsafe extern "C" fn(*mut DBusConnection, u32),
    connection_close: unsafe extern "C" fn(*mut DBusConnection),
    connection_unref: unsafe extern "C" fn(*mut DBusConnection),
    connection_flush: unsafe extern "C" fn(*mut DBusConnection),
    connection_send_with_reply_and_block: unsafe extern "C" fn(
        *mut DBusConnection,
        *mut DBusMessage,
        c_int,
        *mut DBusError,
    ) -> *mut DBusMessage,
    connection_read_write: unsafe extern "C" fn(*mut DBusConnection, c_int) -> u32,
    connection_pop_message: unsafe extern "C" fn(*mut DBusConnection) -> *mut DBusMessage,
    message_new_method_call: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> *mut DBusMessage,
    message_unref: unsafe extern "C" fn(*mut DBusMessage),
    message_get_type: unsafe extern "C" fn(*mut DBusMessage) -> c_int,
    message_is_signal: unsafe extern "C" fn(*mut DBusMessage, *const c_char, *const c_char) -> u32,
    message_get_path: unsafe extern "C" fn(*mut DBusMessage) -> *const c_char,
    message_iter_init: unsafe extern "C" fn(*mut DBusMessage, *mut DBusMessageIter) -> u32,
    message_iter_init_append: unsafe extern "C" fn(*mut DBusMessage, *mut DBusMessageIter),
    message_iter_append_basic:
        unsafe extern "C" fn(*mut DBusMessageIter, c_int, *const c_void) -> u32,
    message_iter_open_container: unsafe extern "C" fn(
        *mut DBusMessageIter,
        c_int,
        *const c_char,
        *mut DBusMessageIter,
    ) -> u32,
    message_iter_close_container:
        unsafe extern "C" fn(*mut DBusMessageIter, *mut DBusMessageIter) -> u32,
    message_iter_get_arg_type: unsafe extern "C" fn(*mut DBusMessageIter) -> c_int,
    message_iter_get_basic: unsafe extern "C" fn(*mut DBusMessageIter, *mut c_void),
    message_iter_recurse: unsafe extern "C" fn(*mut DBusMessageIter, *mut DBusMessageIter),
    message_iter_next: unsafe extern "C" fn(*mut DBusMessageIter) -> u32,
}

// SAFETY: `DbusLib` holds immutable function pointers and a process-lifetime dlopen handle.
unsafe impl Send for DbusLib {}
// SAFETY: same as above.
unsafe impl Sync for DbusLib {}

static DBUS_LIB: OnceLock<Result<DbusLib, String>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    let sym = libc::dlsym(handle, name.as_ptr());
    if sym.is_null() {
        return Err(format!("missing symbol {}", name.to_string_lossy()));
    }
    Ok(std::mem::transmute_copy(&sym))
}

fn dbus_lib() -> Result<&'static DbusLib, String> {
    DBUS_LIB
        .get_or_init(|| {
            // SAFETY: dlopen loads libdbus-1 at runtime without compile-time linkage.
            let handle = unsafe { libc::dlopen(c"libdbus-1.so.3".as_ptr(), libc::RTLD_NOW) };
            if handle.is_null() {
                return Err("libdbus-1.so.3 not available".to_owned());
            }
            // SAFETY: every symbol is resolved against the loaded libdbus-1 handle.
            let loaded = unsafe {
                (|| -> Result<DbusLib, String> {
                    Ok(DbusLib {
                        _handle: handle,
                        error_init: load_sym(handle, c"dbus_error_init")?,
                        error_free: load_sym(handle, c"dbus_error_free")?,
                        error_is_set: load_sym(handle, c"dbus_error_is_set")?,
                        bus_get_private: load_sym(handle, c"dbus_bus_get_private")?,
                        bus_get_unique_name: load_sym(handle, c"dbus_bus_get_unique_name")?,
                        bus_add_match: load_sym(handle, c"dbus_bus_add_match")?,
                        bus_remove_match: load_sym(handle, c"dbus_bus_remove_match")?,
                        connection_set_exit_on_disconnect: load_sym(
                            handle,
                            c"dbus_connection_set_exit_on_disconnect",
                        )?,
                        connection_close: load_sym(handle, c"dbus_connection_close")?,
                        connection_unref: load_sym(handle, c"dbus_connection_unref")?,
                        connection_flush: load_sym(handle, c"dbus_connection_flush")?,
                        connection_send_with_reply_and_block: load_sym(
                            handle,
                            c"dbus_connection_send_with_reply_and_block",
                        )?,
                        connection_read_write: load_sym(handle, c"dbus_connection_read_write")?,
                        connection_pop_message: load_sym(handle, c"dbus_connection_pop_message")?,
                        message_new_method_call: load_sym(handle, c"dbus_message_new_method_call")?,
                        message_unref: load_sym(handle, c"dbus_message_unref")?,
                        message_get_type: load_sym(handle, c"dbus_message_get_type")?,
                        message_is_signal: load_sym(handle, c"dbus_message_is_signal")?,
                        message_get_path: load_sym(handle, c"dbus_message_get_path")?,
                        message_iter_init: load_sym(handle, c"dbus_message_iter_init")?,
                        message_iter_init_append: load_sym(
                            handle,
                            c"dbus_message_iter_init_append",
                        )?,
                        message_iter_append_basic: load_sym(
                            handle,
                            c"dbus_message_iter_append_basic",
                        )?,
                        message_iter_open_container: load_sym(
                            handle,
                            c"dbus_message_iter_open_container",
                        )?,
                        message_iter_close_container: load_sym(
                            handle,
                            c"dbus_message_iter_close_container",
                        )?,
                        message_iter_get_arg_type: load_sym(
                            handle,
                            c"dbus_message_iter_get_arg_type",
                        )?,
                        message_iter_get_basic: load_sym(handle, c"dbus_message_iter_get_basic")?,
                        message_iter_recurse: load_sym(handle, c"dbus_message_iter_recurse")?,
                        message_iter_next: load_sym(handle, c"dbus_message_iter_next")?,
                    })
                })()
            };
            if loaded.is_err() {
                // SAFETY: cleanup handle if any symbol failed.
                unsafe {
                    libc::dlclose(handle);
                }
            }
            loaded
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct DbusSession {
    lib: &'static DbusLib,
    conn: *mut DBusConnection,
    unique_name: String,
    session_handle: Option<String>,
    next_token: u64,
}

impl DbusSession {
    fn connect() -> Result<Self, String> {
        let lib = dbus_lib()?;
        let mut err = DBusError::default();
        // SAFETY: libdbus error init + session bus private connection.
        unsafe {
            (lib.error_init)(&mut err);
            let conn = (lib.bus_get_private)(DBUS_BUS_SESSION, &mut err);
            if conn.is_null() {
                let msg = dbus_error_string(lib, &mut err);
                return Err(format!("D-Bus session bus connect failed: {msg}"));
            }
            (lib.connection_set_exit_on_disconnect)(conn, 0);
            let name_ptr = (lib.bus_get_unique_name)(conn);
            if name_ptr.is_null() {
                (lib.connection_close)(conn);
                (lib.connection_unref)(conn);
                return Err("D-Bus session bus returned no unique name".to_owned());
            }
            let unique_name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
            Ok(Self {
                lib,
                conn,
                unique_name,
                session_handle: None,
                next_token: 1,
            })
        }
    }

    fn next_token(&mut self, prefix: &str) -> String {
        static GLOBAL_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = GLOBAL_SEQ.fetch_add(1, Ordering::Relaxed);
        let local = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        format!("snailxr_{prefix}_{}_{seq}_{local}", std::process::id())
    }

    fn create_session(&mut self, stop: &AtomicBool) -> Result<String, String> {
        let handle_token = self.next_token("cs");
        let session_token = self.next_token("sess");
        let expected_path = portal_request_path(&self.unique_name, &handle_token)?;
        let rule = self.add_request_match(&expected_path)?;

        let res = (|| -> Result<String, String> {
            let msg = self.new_screencast_call(c"CreateSession")?;
            let reply = unsafe {
                let mut iter = DBusMessageIter::default();
                (self.lib.message_iter_init_append)(msg, &mut iter);
                let mut dict = DBusMessageIter::default();
                if (self.lib.message_iter_open_container)(
                    &mut iter,
                    DBUS_TYPE_ARRAY,
                    c"{sv}".as_ptr(),
                    &mut dict,
                ) == 0
                {
                    (self.lib.message_unref)(msg);
                    return Err("D-Bus OOM opening CreateSession dict".to_owned());
                }
                append_dict_str(self.lib, &mut dict, c"handle_token", &handle_token)?;
                append_dict_str(self.lib, &mut dict, c"session_handle_token", &session_token)?;
                (self.lib.message_iter_close_container)(&mut iter, &mut dict);
                self.send_and_block(msg, 10_000)?
            };
            let req_path = extract_object_path(self.lib, reply).unwrap_or(expected_path.clone());
            unsafe { (self.lib.message_unref)(reply) };

            let signal = self.wait_response(&req_path, Duration::from_secs(15), stop)?;
            let parsed = parse_create_session_response(self.lib, signal);
            unsafe { (self.lib.message_unref)(signal) };
            parsed
        })();

        self.remove_match(&rule);
        if let Ok(ref handle) = res {
            self.session_handle = Some(handle.clone());
        }
        res
    }

    fn select_sources(
        &mut self,
        session_handle: &str,
        restore_token: Option<&str>,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        let handle_token = self.next_token("ss");
        let expected_path = portal_request_path(&self.unique_name, &handle_token)?;
        let rule = self.add_request_match(&expected_path)?;
        let session_c = CString::new(session_handle).map_err(|_| "invalid session handle")?;

        let res = (|| -> Result<(), String> {
            let msg = self.new_screencast_call(c"SelectSources")?;
            let reply = unsafe {
                let mut iter = DBusMessageIter::default();
                (self.lib.message_iter_init_append)(msg, &mut iter);
                let path_ptr = session_c.as_ptr();
                (self.lib.message_iter_append_basic)(
                    &mut iter,
                    DBUS_TYPE_OBJECT_PATH,
                    (&path_ptr as *const *const c_char).cast(),
                );
                let mut dict = DBusMessageIter::default();
                if (self.lib.message_iter_open_container)(
                    &mut iter,
                    DBUS_TYPE_ARRAY,
                    c"{sv}".as_ptr(),
                    &mut dict,
                ) == 0
                {
                    (self.lib.message_unref)(msg);
                    return Err("D-Bus OOM opening SelectSources dict".to_owned());
                }
                append_dict_str(self.lib, &mut dict, c"handle_token", &handle_token)?;
                // types = 1 (MONITOR)
                append_dict_u32(self.lib, &mut dict, c"types", 1)?;
                // multiple = false (single monitor stream)
                append_dict_bool(self.lib, &mut dict, c"multiple", false)?;
                // cursor_mode = 2 (EMBEDDED, universally supported across compositors)
                append_dict_u32(self.lib, &mut dict, c"cursor_mode", 2)?;
                // persist_mode = 2 (persist across server restarts via restore_token)
                append_dict_u32(self.lib, &mut dict, c"persist_mode", 2)?;
                if let Some(token) = restore_token.filter(|t| !t.is_empty()) {
                    append_dict_str(self.lib, &mut dict, c"restore_token", token)?;
                }
                (self.lib.message_iter_close_container)(&mut iter, &mut dict);
                self.send_and_block(msg, 10_000)?
            };
            let req_path = extract_object_path(self.lib, reply).unwrap_or(expected_path.clone());
            unsafe { (self.lib.message_unref)(reply) };

            let signal = self.wait_response(&req_path, Duration::from_secs(15), stop)?;
            let code = extract_response_code(self.lib, signal)?;
            unsafe { (self.lib.message_unref)(signal) };
            check_portal_response_code("SelectSources", code)
        })();

        self.remove_match(&rule);
        res
    }

    fn start_session(
        &mut self,
        session_handle: &str,
        stop: &AtomicBool,
    ) -> Result<PortalStartReply, String> {
        let handle_token = self.next_token("st");
        let expected_path = portal_request_path(&self.unique_name, &handle_token)?;
        let rule = self.add_request_match(&expected_path)?;
        let session_c = CString::new(session_handle).map_err(|_| "invalid session handle")?;

        let res = (|| -> Result<PortalStartReply, String> {
            let msg = self.new_screencast_call(c"Start")?;
            let reply = unsafe {
                let mut iter = DBusMessageIter::default();
                (self.lib.message_iter_init_append)(msg, &mut iter);
                let path_ptr = session_c.as_ptr();
                (self.lib.message_iter_append_basic)(
                    &mut iter,
                    DBUS_TYPE_OBJECT_PATH,
                    (&path_ptr as *const *const c_char).cast(),
                );
                let parent_ptr = c"".as_ptr();
                (self.lib.message_iter_append_basic)(
                    &mut iter,
                    DBUS_TYPE_STRING,
                    (&parent_ptr as *const *const c_char).cast(),
                );
                let mut dict = DBusMessageIter::default();
                if (self.lib.message_iter_open_container)(
                    &mut iter,
                    DBUS_TYPE_ARRAY,
                    c"{sv}".as_ptr(),
                    &mut dict,
                ) == 0
                {
                    (self.lib.message_unref)(msg);
                    return Err("D-Bus OOM opening Start dict".to_owned());
                }
                append_dict_str(self.lib, &mut dict, c"handle_token", &handle_token)?;
                (self.lib.message_iter_close_container)(&mut iter, &mut dict);
                self.send_and_block(msg, 10_000)?
            };
            let req_path = extract_object_path(self.lib, reply).unwrap_or(expected_path.clone());
            unsafe { (self.lib.message_unref)(reply) };

            // Generous timeout while user interacts with OS screen picker dialog.
            let signal = self.wait_response(&req_path, Duration::from_secs(120), stop)?;
            let parsed = parse_start_response(self.lib, signal);
            unsafe { (self.lib.message_unref)(signal) };
            parsed
        })();

        self.remove_match(&rule);
        res
    }

    fn open_pipewire_remote(&self, session_handle: &str) -> Result<OwnedFd, String> {
        let session_c = CString::new(session_handle).map_err(|_| "invalid session handle")?;
        let msg = self.new_screencast_call(c"OpenPipeWireRemote")?;
        let reply = unsafe {
            let mut iter = DBusMessageIter::default();
            (self.lib.message_iter_init_append)(msg, &mut iter);
            let path_ptr = session_c.as_ptr();
            (self.lib.message_iter_append_basic)(
                &mut iter,
                DBUS_TYPE_OBJECT_PATH,
                (&path_ptr as *const *const c_char).cast(),
            );
            let mut dict = DBusMessageIter::default();
            if (self.lib.message_iter_open_container)(
                &mut iter,
                DBUS_TYPE_ARRAY,
                c"{sv}".as_ptr(),
                &mut dict,
            ) == 0
            {
                (self.lib.message_unref)(msg);
                return Err("D-Bus OOM opening OpenPipeWireRemote dict".to_owned());
            }
            (self.lib.message_iter_close_container)(&mut iter, &mut dict);
            self.send_and_block(msg, 10_000)?
        };
        let fd_res = unsafe {
            let mut iter = DBusMessageIter::default();
            if (self.lib.message_iter_init)(reply, &mut iter) == 0
                || (self.lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_UNIX_FD
            {
                Err("OpenPipeWireRemote reply did not contain a UNIX_FD".to_owned())
            } else {
                let mut raw_fd: c_int = -1;
                (self.lib.message_iter_get_basic)(&mut iter, (&mut raw_fd as *mut c_int).cast());
                if raw_fd < 0 {
                    Err("OpenPipeWireRemote returned invalid fd".to_owned())
                } else {
                    // libdbus returns a newly duped fd for DBUS_TYPE_UNIX_FD; ensure CLOEXEC.
                    let flags = libc::fcntl(raw_fd, libc::F_GETFD);
                    if flags >= 0 {
                        let _ = libc::fcntl(raw_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                    }
                    Ok(OwnedFd::from_raw_fd(raw_fd))
                }
            }
        };
        unsafe { (self.lib.message_unref)(reply) };
        fd_res
    }

    fn close_session(&mut self) {
        let Some(handle) = self.session_handle.take() else {
            return;
        };
        let Ok(path_c) = CString::new(handle) else {
            return;
        };
        unsafe {
            let msg = (self.lib.message_new_method_call)(
                c"org.freedesktop.portal.Desktop".as_ptr(),
                path_c.as_ptr(),
                c"org.freedesktop.portal.Session".as_ptr(),
                c"Close".as_ptr(),
            );
            if msg.is_null() {
                return;
            }
            let mut err = DBusError::default();
            (self.lib.error_init)(&mut err);
            let reply =
                (self.lib.connection_send_with_reply_and_block)(self.conn, msg, 1_000, &mut err);
            (self.lib.message_unref)(msg);
            if !reply.is_null() {
                (self.lib.message_unref)(reply);
            }
            (self.lib.error_free)(&mut err);
            (self.lib.connection_flush)(self.conn);
        }
    }

    fn new_screencast_call(&self, method: &CStr) -> Result<*mut DBusMessage, String> {
        let msg = unsafe {
            (self.lib.message_new_method_call)(
                c"org.freedesktop.portal.Desktop".as_ptr(),
                c"/org/freedesktop/portal/desktop".as_ptr(),
                c"org.freedesktop.portal.ScreenCast".as_ptr(),
                method.as_ptr(),
            )
        };
        if msg.is_null() {
            Err("D-Bus failed to allocate method call".to_owned())
        } else {
            Ok(msg)
        }
    }

    unsafe fn send_and_block(
        &self,
        msg: *mut DBusMessage,
        timeout_ms: c_int,
    ) -> Result<*mut DBusMessage, String> {
        let mut err = DBusError::default();
        (self.lib.error_init)(&mut err);
        let reply =
            (self.lib.connection_send_with_reply_and_block)(self.conn, msg, timeout_ms, &mut err);
        (self.lib.message_unref)(msg);
        if reply.is_null() {
            let text = dbus_error_string(self.lib, &mut err);
            return Err(format!("D-Bus portal call failed: {text}"));
        }
        (self.lib.error_free)(&mut err);
        Ok(reply)
    }

    fn add_request_match(&self, request_path: &str) -> Result<CString, String> {
        let rule_str = format!(
            "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{request_path}'"
        );
        let rule = CString::new(rule_str).map_err(|_| "invalid match rule")?;
        unsafe {
            let mut err = DBusError::default();
            (self.lib.error_init)(&mut err);
            (self.lib.bus_add_match)(self.conn, rule.as_ptr(), &mut err);
            (self.lib.connection_flush)(self.conn);
            if (self.lib.error_is_set)(&err) != 0 {
                let text = dbus_error_string(self.lib, &mut err);
                return Err(format!("D-Bus add_match failed: {text}"));
            }
            (self.lib.error_free)(&mut err);
        }
        Ok(rule)
    }

    fn remove_match(&self, rule: &CStr) {
        unsafe {
            (self.lib.bus_remove_match)(self.conn, rule.as_ptr(), ptr::null_mut());
            (self.lib.connection_flush)(self.conn);
        }
    }

    fn wait_response(
        &self,
        expected_path: &str,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<*mut DBusMessage, String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if stop.load(Ordering::Acquire) {
                return Err("portal capture cancelled".to_owned());
            }
            unsafe {
                if (self.lib.connection_read_write)(self.conn, 100) == 0 {
                    return Err("D-Bus session bus disconnected".to_owned());
                }
                loop {
                    let msg = (self.lib.connection_pop_message)(self.conn);
                    if msg.is_null() {
                        break;
                    }
                    let is_response = (self.lib.message_get_type)(msg) == DBUS_MESSAGE_TYPE_SIGNAL
                        && (self.lib.message_is_signal)(
                            msg,
                            c"org.freedesktop.portal.Request".as_ptr(),
                            c"Response".as_ptr(),
                        ) != 0;
                    if is_response {
                        let path_ptr = (self.lib.message_get_path)(msg);
                        let matches = !path_ptr.is_null()
                            && CStr::from_ptr(path_ptr).to_str().ok() == Some(expected_path);
                        if matches {
                            return Ok(msg);
                        }
                    }
                    (self.lib.message_unref)(msg);
                }
            }
        }
        Err("timed out waiting for xdg-desktop-portal Response".to_owned())
    }
}

impl Drop for DbusSession {
    fn drop(&mut self) {
        self.close_session();
        unsafe {
            (self.lib.connection_close)(self.conn);
            (self.lib.connection_unref)(self.conn);
        }
    }
}

unsafe fn dbus_error_string(lib: &DbusLib, err: &mut DBusError) -> String {
    let text = if !err.message.is_null() {
        CStr::from_ptr(err.message).to_string_lossy().into_owned()
    } else if !err.name.is_null() {
        CStr::from_ptr(err.name).to_string_lossy().into_owned()
    } else {
        "unknown D-Bus error".to_owned()
    };
    (lib.error_free)(err);
    text
}

unsafe fn append_dict_entry(
    lib: &DbusLib,
    dict: &mut DBusMessageIter,
    key: &CStr,
    variant_sig: &CStr,
    val_type: c_int,
    val_ptr: *const c_void,
) -> Result<(), String> {
    let mut entry = DBusMessageIter::default();
    if (lib.message_iter_open_container)(dict, DBUS_TYPE_DICT_ENTRY, ptr::null(), &mut entry) == 0 {
        return Err("D-Bus OOM opening dict entry".to_owned());
    }
    let key_ptr = key.as_ptr();
    (lib.message_iter_append_basic)(
        &mut entry,
        DBUS_TYPE_STRING,
        (&key_ptr as *const *const c_char).cast(),
    );
    let mut variant = DBusMessageIter::default();
    if (lib.message_iter_open_container)(
        &mut entry,
        DBUS_TYPE_VARIANT,
        variant_sig.as_ptr(),
        &mut variant,
    ) == 0
    {
        return Err("D-Bus OOM opening variant".to_owned());
    }
    (lib.message_iter_append_basic)(&mut variant, val_type, val_ptr);
    (lib.message_iter_close_container)(&mut entry, &mut variant);
    (lib.message_iter_close_container)(dict, &mut entry);
    Ok(())
}

unsafe fn append_dict_str(
    lib: &DbusLib,
    dict: &mut DBusMessageIter,
    key: &CStr,
    value: &str,
) -> Result<(), String> {
    let value_c = CString::new(value).map_err(|_| "NUL byte in D-Bus string")?;
    let val_ptr = value_c.as_ptr();
    append_dict_entry(
        lib,
        dict,
        key,
        c"s",
        DBUS_TYPE_STRING,
        (&val_ptr as *const *const c_char).cast(),
    )
}

unsafe fn append_dict_u32(
    lib: &DbusLib,
    dict: &mut DBusMessageIter,
    key: &CStr,
    value: u32,
) -> Result<(), String> {
    append_dict_entry(
        lib,
        dict,
        key,
        c"u",
        DBUS_TYPE_UINT32,
        (&value as *const u32).cast(),
    )
}

unsafe fn append_dict_bool(
    lib: &DbusLib,
    dict: &mut DBusMessageIter,
    key: &CStr,
    value: bool,
) -> Result<(), String> {
    let flag: u32 = u32::from(value);
    append_dict_entry(
        lib,
        dict,
        key,
        c"b",
        DBUS_TYPE_BOOLEAN,
        (&flag as *const u32).cast(),
    )
}

fn extract_object_path(lib: &DbusLib, msg: *mut DBusMessage) -> Option<String> {
    unsafe {
        let mut iter = DBusMessageIter::default();
        if (lib.message_iter_init)(msg, &mut iter) == 0 {
            return None;
        }
        if (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_OBJECT_PATH {
            return None;
        }
        let mut ptr: *const c_char = ptr::null();
        (lib.message_iter_get_basic)(&mut iter, (&mut ptr as *mut *const c_char).cast());
        (!ptr.is_null()).then(|| CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

fn check_portal_response_code(stage: &str, code: u32) -> Result<(), String> {
    match code {
        0 => Ok(()),
        1 => Err(format!("portal {stage} cancelled by user")),
        other => Err(format!("portal {stage} failed (response={other})")),
    }
}

fn extract_response_code(lib: &DbusLib, signal: *mut DBusMessage) -> Result<u32, String> {
    unsafe {
        let mut iter = DBusMessageIter::default();
        if (lib.message_iter_init)(signal, &mut iter) == 0
            || (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_UINT32
        {
            return Err("malformed portal Request.Response signal".to_owned());
        }
        let mut code: u32 = 2;
        (lib.message_iter_get_basic)(&mut iter, (&mut code as *mut u32).cast());
        Ok(code)
    }
}

fn parse_create_session_response(
    lib: &DbusLib,
    signal: *mut DBusMessage,
) -> Result<String, String> {
    unsafe {
        let mut iter = DBusMessageIter::default();
        if (lib.message_iter_init)(signal, &mut iter) == 0
            || (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_UINT32
        {
            return Err("malformed CreateSession Response".to_owned());
        }
        let mut code: u32 = 2;
        (lib.message_iter_get_basic)(&mut iter, (&mut code as *mut u32).cast());
        check_portal_response_code("CreateSession", code)?;
        if (lib.message_iter_next)(&mut iter) == 0
            || (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_ARRAY
        {
            return Err("CreateSession Response missing results dict".to_owned());
        }
        let mut dict = DBusMessageIter::default();
        (lib.message_iter_recurse)(&mut iter, &mut dict);
        while (lib.message_iter_get_arg_type)(&mut dict) == DBUS_TYPE_DICT_ENTRY {
            let mut entry = DBusMessageIter::default();
            (lib.message_iter_recurse)(&mut dict, &mut entry);
            if let Some(key) = read_iter_string(lib, &mut entry) {
                if key == "session_handle" && (lib.message_iter_next)(&mut entry) != 0 {
                    if let Some(handle) = read_variant_string(lib, &mut entry) {
                        return Ok(handle);
                    }
                }
            }
            if (lib.message_iter_next)(&mut dict) == 0 {
                break;
            }
        }
        Err("CreateSession Response missing session_handle".to_owned())
    }
}

fn parse_start_response(
    lib: &DbusLib,
    signal: *mut DBusMessage,
) -> Result<PortalStartReply, String> {
    unsafe {
        let mut iter = DBusMessageIter::default();
        if (lib.message_iter_init)(signal, &mut iter) == 0
            || (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_UINT32
        {
            return Err("malformed Start Response".to_owned());
        }
        let mut code: u32 = 2;
        (lib.message_iter_get_basic)(&mut iter, (&mut code as *mut u32).cast());
        check_portal_response_code("Start", code)?;
        if (lib.message_iter_next)(&mut iter) == 0
            || (lib.message_iter_get_arg_type)(&mut iter) != DBUS_TYPE_ARRAY
        {
            return Err("Start Response missing results dict".to_owned());
        }

        let mut streams = Vec::new();
        let mut restore_token = None;

        let mut dict = DBusMessageIter::default();
        (lib.message_iter_recurse)(&mut iter, &mut dict);
        while (lib.message_iter_get_arg_type)(&mut dict) == DBUS_TYPE_DICT_ENTRY {
            let mut entry = DBusMessageIter::default();
            (lib.message_iter_recurse)(&mut dict, &mut entry);
            if let Some(key) = read_iter_string(lib, &mut entry) {
                if (lib.message_iter_next)(&mut entry) != 0 {
                    if key == "restore_token" {
                        restore_token = read_variant_string(lib, &mut entry);
                    } else if key == "streams"
                        && (lib.message_iter_get_arg_type)(&mut entry) == DBUS_TYPE_VARIANT
                    {
                        let mut variant = DBusMessageIter::default();
                        (lib.message_iter_recurse)(&mut entry, &mut variant);
                        if (lib.message_iter_get_arg_type)(&mut variant) == DBUS_TYPE_ARRAY {
                            let mut arr = DBusMessageIter::default();
                            (lib.message_iter_recurse)(&mut variant, &mut arr);
                            while (lib.message_iter_get_arg_type)(&mut arr) == DBUS_TYPE_STRUCT {
                                if let Some(stream) = parse_stream_struct(lib, &mut arr) {
                                    streams.push(stream);
                                }
                                if (lib.message_iter_next)(&mut arr) == 0 {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if (lib.message_iter_next)(&mut dict) == 0 {
                break;
            }
        }
        if streams.is_empty() {
            return Err("portal ScreenCast.Start returned no PipeWire streams".to_owned());
        }
        Ok(PortalStartReply {
            streams,
            restore_token,
        })
    }
}

unsafe fn parse_stream_struct(
    lib: &DbusLib,
    struct_iter: &mut DBusMessageIter,
) -> Option<PortalStreamInfo> {
    let mut fields = DBusMessageIter::default();
    (lib.message_iter_recurse)(struct_iter, &mut fields);
    if (lib.message_iter_get_arg_type)(&mut fields) != DBUS_TYPE_UINT32 {
        return None;
    }
    let mut node_id: u32 = 0;
    (lib.message_iter_get_basic)(&mut fields, (&mut node_id as *mut u32).cast());

    let mut size = None;
    let mut position = None;
    let mut connector_id = None;

    if (lib.message_iter_next)(&mut fields) != 0
        && (lib.message_iter_get_arg_type)(&mut fields) == DBUS_TYPE_ARRAY
    {
        let mut props = DBusMessageIter::default();
        (lib.message_iter_recurse)(&mut fields, &mut props);
        while (lib.message_iter_get_arg_type)(&mut props) == DBUS_TYPE_DICT_ENTRY {
            let mut kv = DBusMessageIter::default();
            (lib.message_iter_recurse)(&mut props, &mut kv);
            if let Some(key) = read_iter_string(lib, &mut kv) {
                if (lib.message_iter_next)(&mut kv) != 0 {
                    match key.as_str() {
                        "size" => size = read_variant_i32_pair(lib, &mut kv),
                        "position" => position = read_variant_i32_pair(lib, &mut kv),
                        "id" => connector_id = read_variant_string(lib, &mut kv),
                        _ => {}
                    }
                }
            }
            if (lib.message_iter_next)(&mut props) == 0 {
                break;
            }
        }
    }
    build_portal_stream_info(node_id, size, position, connector_id.as_deref()).ok()
}

unsafe fn read_iter_string(lib: &DbusLib, iter: &mut DBusMessageIter) -> Option<String> {
    let ty = (lib.message_iter_get_arg_type)(iter);
    if ty != DBUS_TYPE_STRING && ty != DBUS_TYPE_OBJECT_PATH {
        return None;
    }
    let mut ptr: *const c_char = ptr::null();
    (lib.message_iter_get_basic)(iter, (&mut ptr as *mut *const c_char).cast());
    (!ptr.is_null()).then(|| CStr::from_ptr(ptr).to_string_lossy().into_owned())
}

unsafe fn read_variant_string(lib: &DbusLib, iter: &mut DBusMessageIter) -> Option<String> {
    if (lib.message_iter_get_arg_type)(iter) != DBUS_TYPE_VARIANT {
        return None;
    }
    let mut inner = DBusMessageIter::default();
    (lib.message_iter_recurse)(iter, &mut inner);
    read_iter_string(lib, &mut inner)
}

unsafe fn read_variant_i32_pair(lib: &DbusLib, iter: &mut DBusMessageIter) -> Option<(i32, i32)> {
    if (lib.message_iter_get_arg_type)(iter) != DBUS_TYPE_VARIANT {
        return None;
    }
    let mut inner = DBusMessageIter::default();
    (lib.message_iter_recurse)(iter, &mut inner);
    if (lib.message_iter_get_arg_type)(&mut inner) != DBUS_TYPE_STRUCT {
        return None;
    }
    let mut fields = DBusMessageIter::default();
    (lib.message_iter_recurse)(&mut inner, &mut fields);
    if (lib.message_iter_get_arg_type)(&mut fields) != DBUS_TYPE_INT32 {
        return None;
    }
    let mut a: i32 = 0;
    (lib.message_iter_get_basic)(&mut fields, (&mut a as *mut i32).cast());
    if (lib.message_iter_next)(&mut fields) == 0
        || (lib.message_iter_get_arg_type)(&mut fields) != DBUS_TYPE_INT32
    {
        return None;
    }
    let mut b: i32 = 0;
    (lib.message_iter_get_basic)(&mut fields, (&mut b as *mut i32).cast());
    Some((a, b))
}

// ---------------------------------------------------------------------------
// Runtime dynamic loader: libpipewire-0.3.so.0
// ---------------------------------------------------------------------------

#[repr(C)]
struct PwThreadLoop {
    _private: [u8; 0],
}
#[repr(C)]
struct PwLoop {
    _private: [u8; 0],
}
#[repr(C)]
struct PwContext {
    _private: [u8; 0],
}
#[repr(C)]
struct PwCore {
    _private: [u8; 0],
}
#[repr(C)]
struct PwProperties {
    _private: [u8; 0],
}
#[repr(C)]
struct PwStream {
    _private: [u8; 0],
}

#[repr(C)]
struct SpaPod {
    size: u32,
    pod_type: u32,
}

#[repr(C)]
#[derive(Default)]
struct SpaHook {
    _opaque: [usize; 6], // 48 bytes on 64-bit Linux
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: u32,
}

#[repr(C)]
struct SpaData {
    data_type: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaMeta {
    meta_type: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct SpaMetaRegion {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut SpaMeta,
    datas: *mut SpaData,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
    time: u64,
}

#[repr(C)]
struct PwStreamEvents {
    version: u32,
    _pad: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const SpaPod)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    drained: Option<unsafe extern "C" fn(*mut c_void)>,
    command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(*mut c_void)>,
}

struct PipeWireLib {
    _handle: *mut c_void,
    pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pw_properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut PwProperties,
    pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut PwThreadLoop,
    pw_thread_loop_destroy: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_get_loop: unsafe extern "C" fn(*mut PwThreadLoop) -> *mut PwLoop,
    pw_thread_loop_start: unsafe extern "C" fn(*mut PwThreadLoop) -> c_int,
    pw_thread_loop_stop: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_lock: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_unlock: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_context_new: unsafe extern "C" fn(*mut PwLoop, *mut PwProperties, usize) -> *mut PwContext,
    pw_context_destroy: unsafe extern "C" fn(*mut PwContext),
    pw_context_connect_fd:
        unsafe extern "C" fn(*mut PwContext, c_int, *mut PwProperties, usize) -> *mut PwCore,
    pw_core_disconnect: unsafe extern "C" fn(*mut PwCore) -> c_int,
    pw_stream_new:
        unsafe extern "C" fn(*mut PwCore, *const c_char, *mut PwProperties) -> *mut PwStream,
    pw_stream_destroy: unsafe extern "C" fn(*mut PwStream),
    pw_stream_add_listener:
        unsafe extern "C" fn(*mut PwStream, *mut SpaHook, *const PwStreamEvents, *mut c_void),
    pw_stream_connect:
        unsafe extern "C" fn(*mut PwStream, u32, u32, u32, *const *const SpaPod, u32) -> c_int,
    pw_stream_disconnect: unsafe extern "C" fn(*mut PwStream) -> c_int,
    pw_stream_update_params:
        unsafe extern "C" fn(*mut PwStream, *const *const SpaPod, u32) -> c_int,
    pw_stream_dequeue_buffer: unsafe extern "C" fn(*mut PwStream) -> *mut PwBuffer,
    pw_stream_queue_buffer: unsafe extern "C" fn(*mut PwStream, *mut PwBuffer) -> c_int,
}

// SAFETY: `PipeWireLib` holds immutable function pointers and a process-lifetime dlopen handle.
unsafe impl Send for PipeWireLib {}
// SAFETY: same as above.
unsafe impl Sync for PipeWireLib {}

static PW_LIB: OnceLock<Result<PipeWireLib, String>> = OnceLock::new();

fn pipewire_lib() -> Result<&'static PipeWireLib, String> {
    PW_LIB
        .get_or_init(|| {
            // SAFETY: dlopen loads libpipewire-0.3 at runtime without compile-time linkage.
            let handle = unsafe { libc::dlopen(c"libpipewire-0.3.so.0".as_ptr(), libc::RTLD_NOW) };
            if handle.is_null() {
                return Err("libpipewire-0.3.so.0 not available".to_owned());
            }
            // SAFETY: resolve exported symbols from libpipewire-0.3.so.0.
            let loaded = unsafe {
                (|| -> Result<PipeWireLib, String> {
                    let lib = PipeWireLib {
                        _handle: handle,
                        pw_init: load_sym(handle, c"pw_init")?,
                        pw_properties_new_string: load_sym(handle, c"pw_properties_new_string")?,
                        pw_thread_loop_new: load_sym(handle, c"pw_thread_loop_new")?,
                        pw_thread_loop_destroy: load_sym(handle, c"pw_thread_loop_destroy")?,
                        pw_thread_loop_get_loop: load_sym(handle, c"pw_thread_loop_get_loop")?,
                        pw_thread_loop_start: load_sym(handle, c"pw_thread_loop_start")?,
                        pw_thread_loop_stop: load_sym(handle, c"pw_thread_loop_stop")?,
                        pw_thread_loop_lock: load_sym(handle, c"pw_thread_loop_lock")?,
                        pw_thread_loop_unlock: load_sym(handle, c"pw_thread_loop_unlock")?,
                        pw_context_new: load_sym(handle, c"pw_context_new")?,
                        pw_context_destroy: load_sym(handle, c"pw_context_destroy")?,
                        pw_context_connect_fd: load_sym(handle, c"pw_context_connect_fd")?,
                        pw_core_disconnect: load_sym(handle, c"pw_core_disconnect")?,
                        pw_stream_new: load_sym(handle, c"pw_stream_new")?,
                        pw_stream_destroy: load_sym(handle, c"pw_stream_destroy")?,
                        pw_stream_add_listener: load_sym(handle, c"pw_stream_add_listener")?,
                        pw_stream_connect: load_sym(handle, c"pw_stream_connect")?,
                        pw_stream_disconnect: load_sym(handle, c"pw_stream_disconnect")?,
                        pw_stream_update_params: load_sym(handle, c"pw_stream_update_params")?,
                        pw_stream_dequeue_buffer: load_sym(handle, c"pw_stream_dequeue_buffer")?,
                        pw_stream_queue_buffer: load_sym(handle, c"pw_stream_queue_buffer")?,
                    };
                    (lib.pw_init)(ptr::null_mut(), ptr::null_mut());
                    Ok(lib)
                })()
            };
            if loaded.is_err() {
                // SAFETY: cleanup handle if symbol resolution failed.
                unsafe {
                    libc::dlclose(handle);
                }
            }
            loaded
        })
        .as_ref()
        .map_err(Clone::clone)
}

// ---------------------------------------------------------------------------
// PipeWire stream callback state & asynchronous capture handle
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Eq, PartialEq)]
struct DmaBufCacheKey {
    dev: u64,
    ino: u64,
    width: u32,
    height: u32,
    drm_format: u32,
    modifier: u64,
    plane_count: u8,
    offsets: [u32; 4],
    pitches: [u32; 4],
}

struct CachedDmaBuf {
    key: DmaBufCacheKey,
    buffer_id: u64,
}

struct PwStreamState {
    lib: &'static PipeWireLib,
    stream: *mut PwStream,
    stream_info: PortalStreamInfo,
    restore_token: Option<String>,
    supported_modifiers: Vec<u64>,
    max_fps: u16,
    min_frame_interval: Duration,
    last_frame_at: Option<Instant>,
    format: Option<ParsedSpaVideoFormat>,
    sequence: u64,
    next_buffer_id: u64,
    dmabuf_cache: VecDeque<CachedDmaBuf>,
    tx: mpsc::SyncSender<PortalCaptureEvent>,
    latest_shm: Arc<Mutex<Option<PortalShmFrame>>>,
    failed: Arc<AtomicBool>,
}

impl PwStreamState {
    fn emit(&self, event: PortalCaptureEvent) {
        let _ = self.tx.try_send(event);
    }

    fn clear_dmabuf_cache(&mut self) {
        while let Some(entry) = self.dmabuf_cache.pop_front() {
            self.emit(PortalCaptureEvent::UnregisterDmaBuf {
                buffer_id: entry.buffer_id,
            });
        }
    }

    fn lookup_or_register_dmabuf(&mut self, info: &mut BufferInfo, raw_fd: RawFd) -> Option<u64> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(raw_fd, &mut st) } != 0 {
            return None;
        }
        let key = DmaBufCacheKey {
            dev: st.st_dev,
            ino: st.st_ino,
            width: info.width,
            height: info.height,
            drm_format: info.drm_format,
            modifier: info.modifier,
            plane_count: info.plane_count,
            offsets: info.offsets,
            pitches: info.pitches,
        };
        if let Some(pos) = self.dmabuf_cache.iter().position(|e| e.key == key) {
            let entry = self.dmabuf_cache.remove(pos)?;
            let id = entry.buffer_id;
            self.dmabuf_cache.push_back(entry);
            return Some(id);
        }

        let dup_fd = unsafe { libc::fcntl(raw_fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return None;
        }
        // SAFETY: `dup_fd` is a freshly duplicated owned file descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(dup_fd) };
        if self.dmabuf_cache.len() >= PORTAL_DMABUF_CACHE_LIMIT {
            if let Some(evicted) = self.dmabuf_cache.pop_front() {
                self.emit(PortalCaptureEvent::UnregisterDmaBuf {
                    buffer_id: evicted.buffer_id,
                });
            }
        }
        let buffer_id = self.next_buffer_id;
        self.next_buffer_id = self.next_buffer_id.wrapping_add(1).max(1);
        info.buffer_id = buffer_id;
        self.dmabuf_cache.push_back(CachedDmaBuf { key, buffer_id });
        self.emit(PortalCaptureEvent::RegisterDmaBuf {
            info: *info,
            fd: owned,
        });
        Some(buffer_id)
    }
}

unsafe extern "C" fn on_stream_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    if data.is_null() {
        return;
    }
    let st = &mut *(data as *mut PwStreamState);
    if state == PW_STREAM_STATE_ERROR {
        let msg = if error.is_null() {
            "PipeWire stream entered error state".to_owned()
        } else {
            format!(
                "PipeWire stream error: {}",
                CStr::from_ptr(error).to_string_lossy()
            )
        };
        st.failed.store(true, Ordering::Release);
        st.emit(PortalCaptureEvent::Error(msg));
    }
}

unsafe extern "C" fn on_stream_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if data.is_null() || param.is_null() || id != SPA_PARAM_FORMAT {
        return;
    }
    let st = &mut *(data as *mut PwStreamState);
    let body_size = (*param).size as usize;
    if body_size > 1_048_576 {
        return;
    }
    let bytes = std::slice::from_raw_parts(param.cast::<u8>(), 8 + body_size);
    let Ok(parsed) = parse_spa_video_format_pod(bytes) else {
        return;
    };

    if parsed.modifier_dont_fixate && !parsed.candidate_modifiers.is_empty() {
        if let Some(chosen) =
            select_fixated_modifier(&parsed.candidate_modifiers, &st.supported_modifiers)
        {
            let fixated = build_video_enum_format_pod(
                &[parsed.spa_format],
                Some(&[chosen]),
                false,
                u32::from(st.max_fps),
            );
            let shm_fallback = build_video_enum_format_pod(
                &[
                    SPA_VIDEO_FORMAT_BGRX,
                    SPA_VIDEO_FORMAT_BGRA,
                    SPA_VIDEO_FORMAT_RGBX,
                    SPA_VIDEO_FORMAT_RGBA,
                ],
                None,
                false,
                u32::from(st.max_fps),
            );
            let ptrs = [
                fixated.as_ptr().cast::<SpaPod>(),
                shm_fallback.as_ptr().cast::<SpaPod>(),
            ];
            (st.lib.pw_stream_update_params)(st.stream, ptrs.as_ptr(), ptrs.len() as u32);
            return;
        }
    }

    st.clear_dmabuf_cache();
    st.format = Some(parsed.clone());
    st.stream_info.width = parsed.width;
    st.stream_info.height = parsed.height;
    let output = st.stream_info.to_output_info(parsed.refresh_millihz());
    st.emit(PortalCaptureEvent::Ready {
        outputs: vec![output],
        restore_token: st.restore_token.clone(),
    });

    let allow_dmabuf = parsed.modifier.is_some();
    let buffers_pod = build_buffers_param_pod(allow_dmabuf);
    let meta_header_pod = build_meta_param_pod(SPA_META_HEADER, 32);
    let meta_crop_pod = build_meta_param_pod(
        SPA_META_VIDEO_CROP,
        std::mem::size_of::<SpaMetaRegion>() as i32,
    );
    let ptrs = [
        buffers_pod.as_ptr().cast::<SpaPod>(),
        meta_header_pod.as_ptr().cast::<SpaPod>(),
        meta_crop_pod.as_ptr().cast::<SpaPod>(),
    ];
    (st.lib.pw_stream_update_params)(st.stream, ptrs.as_ptr(), ptrs.len() as u32);
}

unsafe extern "C" fn on_stream_remove_buffer(data: *mut c_void, _buf: *mut PwBuffer) {
    if data.is_null() {
        return;
    }
    let st = &mut *(data as *mut PwStreamState);
    // Conservative pool reset: any retired buffer triggers clean re-registration.
    st.clear_dmabuf_cache();
}

unsafe extern "C" fn on_stream_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let st = &mut *(data as *mut PwStreamState);
    // Drain to the newest available buffer to minimize latency.
    let mut newest: *mut PwBuffer = ptr::null_mut();
    loop {
        let next = (st.lib.pw_stream_dequeue_buffer)(st.stream);
        if next.is_null() {
            break;
        }
        if !newest.is_null() {
            (st.lib.pw_stream_queue_buffer)(st.stream, newest);
        }
        newest = next;
    }
    if newest.is_null() {
        return;
    }

    let now = Instant::now();
    let rate_limited = !st.min_frame_interval.is_zero()
        && st
            .last_frame_at
            .is_some_and(|at| now.duration_since(at) < st.min_frame_interval);

    if !rate_limited {
        if let Some(format) = st.format.clone() {
            let spa_buf = (*newest).buffer;
            if !spa_buf.is_null() && (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() {
                let crop = extract_spa_crop(spa_buf);
                let n_datas = ((*spa_buf).n_datas as usize).min(4);
                let datas = std::slice::from_raw_parts((*spa_buf).datas, n_datas);
                let mut planes = Vec::with_capacity(n_datas);
                for d in datas {
                    let (offset, size, stride, flags) = if !d.chunk.is_null() {
                        (
                            (*d.chunk).offset,
                            (*d.chunk).size,
                            (*d.chunk).stride,
                            (*d.chunk).flags,
                        )
                    } else {
                        (0, 0, 0, SPA_CHUNK_FLAG_CORRUPTED)
                    };
                    planes.push(PipeWirePlaneDesc {
                        data_type: d.data_type,
                        fd: d.fd,
                        map_offset: d.mapoffset,
                        max_size: d.maxsize,
                        chunk_offset: offset,
                        chunk_size: size,
                        chunk_stride: stride,
                        chunk_flags: flags,
                    });
                }

                match map_pipewire_buffer(1, &format, &planes, crop) {
                    Ok(PipeWireBufferMapping::DmaBuf {
                        mut info,
                        primary_fd,
                        crop,
                    }) => {
                        if let Some(buffer_id) = st.lookup_or_register_dmabuf(&mut info, primary_fd)
                        {
                            st.sequence = st.sequence.wrapping_add(1);
                            st.last_frame_at = Some(now);
                            st.emit(PortalCaptureEvent::DmaBufFrame(CaptureFrame {
                                sequence: st.sequence,
                                crtc_id: st.stream_info.node_id.max(1),
                                buffer_id,
                                vblank_ns: monotonic_now_ns(),
                                skipped_vblanks: 0,
                                source: crop,
                                cursor_buffer_id: 0,
                                cursor_position: [0, 0],
                                hidden_overlays: 0,
                                flags: FRAME_FLAG_CONTENT_CHANGED,
                            }));
                        }
                    }
                    Ok(PipeWireBufferMapping::Shm {
                        fd,
                        width,
                        height,
                        drm_format,
                        offset,
                        size,
                        stride,
                        crop,
                        ..
                    }) => {
                        let raw_ptr = datas[0].data;
                        let map_offset = datas[0].mapoffset as usize;
                        if let Some(pixels) = copy_shm_pixels(raw_ptr, fd, map_offset, offset, size)
                        {
                            st.sequence = st.sequence.wrapping_add(1);
                            st.last_frame_at = Some(now);
                            if let Ok(mut slot) = st.latest_shm.lock() {
                                *slot = Some(PortalShmFrame {
                                    sequence: st.sequence,
                                    crtc_id: st.stream_info.node_id.max(1),
                                    width,
                                    height,
                                    drm_format,
                                    stride: stride as u32,
                                    crop,
                                    pixels,
                                });
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
        }
    }

    (st.lib.pw_stream_queue_buffer)(st.stream, newest);
}

unsafe fn extract_spa_crop(spa_buf: *mut SpaBuffer) -> Option<[u32; 4]> {
    let n_metas = (*spa_buf).n_metas as usize;
    if n_metas == 0 || (*spa_buf).metas.is_null() {
        return None;
    }
    let metas = std::slice::from_raw_parts((*spa_buf).metas, n_metas);
    for meta in metas {
        if meta.meta_type == SPA_META_VIDEO_CROP
            && !meta.data.is_null()
            && (meta.size as usize) >= std::mem::size_of::<SpaMetaRegion>()
        {
            let region = &*(meta.data as *const SpaMetaRegion);
            if region.x >= 0 && region.y >= 0 && region.width > 0 && region.height > 0 {
                return Some([
                    region.x as u32,
                    region.y as u32,
                    region.width,
                    region.height,
                ]);
            }
        }
    }
    None
}

unsafe fn copy_shm_pixels(
    mapped_ptr: *mut c_void,
    memfd: Option<RawFd>,
    map_offset: usize,
    chunk_offset: usize,
    chunk_size: usize,
) -> Option<Vec<u8>> {
    if chunk_size == 0 || chunk_size > 128 * 1024 * 1024 {
        return None;
    }
    if !mapped_ptr.is_null() {
        let src = std::slice::from_raw_parts(mapped_ptr.cast::<u8>().add(chunk_offset), chunk_size);
        return Some(src.to_vec());
    }
    let fd = memfd?;
    let total_offset = map_offset.checked_add(chunk_offset)?;
    let page_size = (libc::sysconf(libc::_SC_PAGESIZE) as usize).max(4096);
    let aligned_off = total_offset & !(page_size - 1);
    let delta = total_offset - aligned_off;
    let map_len = delta.checked_add(chunk_size)?;
    let ptr = libc::mmap(
        ptr::null_mut(),
        map_len,
        libc::PROT_READ,
        libc::MAP_SHARED,
        fd,
        aligned_off as libc::off_t,
    );
    if ptr == libc::MAP_FAILED {
        return None;
    }
    let pixels = std::slice::from_raw_parts(ptr.cast::<u8>().add(delta), chunk_size).to_vec();
    libc::munmap(ptr, map_len);
    Some(pixels)
}

fn monotonic_now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) == 0 {
            return (ts.tv_sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(ts.tv_nsec as u64);
        }
    }
    0
}

/// Non-blocking handle to a running `xdg-desktop-portal` + PipeWire session.
pub struct PortalCaptureHandle {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<PortalCaptureEvent>,
    latest_shm: Arc<Mutex<Option<PortalShmFrame>>>,
    thread: Option<JoinHandle<()>>,
}

impl PortalCaptureHandle {
    /// Starts the portal D-Bus handshake and PipeWire stream on a background
    /// worker thread so the caller (VR frame-host loop) never blocks.
    pub fn start(config: PortalCaptureConfig) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(PORTAL_EVENT_QUEUE_LIMIT);
        let latest_shm = Arc::new(Mutex::new(None));
        let thread_stop = Arc::clone(&stop);
        let thread_shm = Arc::clone(&latest_shm);
        let thread = thread::Builder::new()
            .name("snailxr-portal-cap".into())
            .spawn(move || {
                if let Err(error) = run_portal_worker(config, &thread_stop, &tx, thread_shm) {
                    if !thread_stop.load(Ordering::Acquire) {
                        let _ = tx.try_send(PortalCaptureEvent::Error(error));
                    }
                }
                let _ = tx.try_send(PortalCaptureEvent::Closed);
            })
            .ok();
        Self {
            stop,
            rx,
            latest_shm,
            thread,
        }
    }

    /// Drains the next queued portal/PipeWire event without blocking.
    pub fn try_recv(&self) -> Option<PortalCaptureEvent> {
        if let Ok(event) = self.rx.try_recv() {
            return Some(event);
        }
        if let Ok(mut slot) = self.latest_shm.lock() {
            if let Some(frame) = slot.take() {
                return Some(PortalCaptureEvent::ShmFrame(frame));
            }
        }
        None
    }

    /// Signals the background thread to disconnect PipeWire and close the
    /// portal session cleanly.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            // Avoid blocking the VR frame-host thread if a D-Bus call is winding down;
            // the thread checks `stop` every <= 100 ms and closes the portal session.
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for PortalCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn portal_restore_token_path() -> Option<std::path::PathBuf> {
    let absolute = |var: &str| {
        std::env::var_os(var)
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("XDG_STATE_HOME")
        .map(|s| s.join("snailxr/portal_restore_token"))
        .or_else(|| absolute("HOME").map(|h| h.join(".local/state/snailxr/portal_restore_token")))
}

fn load_persisted_restore_token() -> Option<String> {
    let path = portal_restore_token_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty() && trimmed.len() <= 512).then(|| trimmed.to_owned())
}

fn save_persisted_restore_token(token: &str) {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return;
    }
    let Some(path) = portal_restore_token_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if std::fs::write(&path, trimmed).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

fn run_portal_worker(
    config: PortalCaptureConfig,
    stop: &AtomicBool,
    tx: &mpsc::SyncSender<PortalCaptureEvent>,
    latest_shm: Arc<Mutex<Option<PortalShmFrame>>>,
) -> Result<(), String> {
    let pw = pipewire_lib()?;
    let mut dbus = DbusSession::connect()?;
    let session_handle = dbus.create_session(stop)?;
    let effective_token = config
        .restore_token
        .clone()
        .or_else(load_persisted_restore_token);
    dbus.select_sources(&session_handle, effective_token.as_deref(), stop)?;
    let start_reply = dbus.start_session(&session_handle, stop)?;
    if let Some(ref token) = start_reply.restore_token {
        save_persisted_restore_token(token);
    }
    let pw_fd = dbus.open_pipewire_remote(&session_handle)?;

    let outputs: Vec<OutputInfo> = start_reply
        .streams
        .iter()
        .map(|s| s.to_output_info(60_000))
        .collect();
    let _ = tx.try_send(PortalCaptureEvent::Ready {
        outputs,
        restore_token: start_reply.restore_token.clone(),
    });

    let primary_stream = start_reply
        .streams
        .into_iter()
        .next()
        .ok_or_else(|| "no PipeWire stream available".to_owned())?;

    let mut supported_modifiers = config.supported_modifiers;
    if !supported_modifiers.contains(&DRM_FORMAT_MOD_LINEAR) {
        supported_modifiers.push(DRM_FORMAT_MOD_LINEAR);
    }
    let mut advertised_modifiers = supported_modifiers.clone();
    if !advertised_modifiers.contains(&DRM_FORMAT_MOD_INVALID) {
        advertised_modifiers.push(DRM_FORMAT_MOD_INVALID);
    }

    let dmabuf_formats = [
        SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_BGRA,
        SPA_VIDEO_FORMAT_RGBX,
        SPA_VIDEO_FORMAT_RGBA,
        SPA_VIDEO_FORMAT_XRGB_210LE,
        SPA_VIDEO_FORMAT_ARGB_210LE,
        SPA_VIDEO_FORMAT_XBGR_210LE,
        SPA_VIDEO_FORMAT_ABGR_210LE,
    ];
    let shm_formats = [
        SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_BGRA,
        SPA_VIDEO_FORMAT_RGBX,
        SPA_VIDEO_FORMAT_RGBA,
    ];
    let dmabuf_pod = build_video_enum_format_pod(
        &dmabuf_formats,
        Some(&advertised_modifiers),
        true,
        u32::from(config.max_fps),
    );
    let shm_pod = build_video_enum_format_pod(&shm_formats, None, false, u32::from(config.max_fps));

    let failed = Arc::new(AtomicBool::new(false));
    let min_frame_interval = if config.max_fps > 0 {
        Duration::from_nanos(1_000_000_000 / u64::from(config.max_fps))
    } else {
        Duration::ZERO
    };

    unsafe {
        let thread_loop = (pw.pw_thread_loop_new)(c"snailxr-pw".as_ptr(), ptr::null());
        if thread_loop.is_null() {
            return Err("pw_thread_loop_new failed".to_owned());
        }
        let pw_loop = (pw.pw_thread_loop_get_loop)(thread_loop);
        let context = (pw.pw_context_new)(pw_loop, ptr::null_mut(), 0);
        if context.is_null() {
            (pw.pw_thread_loop_destroy)(thread_loop);
            return Err("pw_context_new failed".to_owned());
        }
        // `pw_context_connect_fd` takes ownership of `pw_fd` on success.
        let raw_pw_fd = pw_fd.as_raw_fd();
        let core = (pw.pw_context_connect_fd)(context, raw_pw_fd, ptr::null_mut(), 0);
        if core.is_null() {
            (pw.pw_context_destroy)(context);
            (pw.pw_thread_loop_destroy)(thread_loop);
            return Err("pw_context_connect_fd failed".to_owned());
        }
        // Core owns the fd now; prevent Rust `OwnedFd` double-close.
        let _ = pw_fd.into_raw_fd();

        let props = (pw.pw_properties_new_string)(
            c"media.type=Video media.category=Capture media.role=Screen".as_ptr(),
        );
        let stream = (pw.pw_stream_new)(core, c"SnailXR Desktop".as_ptr(), props);
        if stream.is_null() {
            (pw.pw_core_disconnect)(core);
            (pw.pw_context_destroy)(context);
            (pw.pw_thread_loop_destroy)(thread_loop);
            return Err("pw_stream_new failed".to_owned());
        }

        let mut state = Box::new(PwStreamState {
            lib: pw,
            stream,
            stream_info: primary_stream.clone(),
            restore_token: start_reply.restore_token,
            supported_modifiers,
            max_fps: config.max_fps,
            min_frame_interval,
            last_frame_at: None,
            format: None,
            sequence: 0,
            next_buffer_id: 1,
            dmabuf_cache: VecDeque::new(),
            tx: tx.clone(),
            latest_shm,
            failed: Arc::clone(&failed),
        });
        let events = PwStreamEvents {
            version: PW_VERSION_STREAM_EVENTS,
            _pad: 0,
            destroy: None,
            state_changed: Some(on_stream_state_changed),
            control_info: None,
            io_changed: None,
            param_changed: Some(on_stream_param_changed),
            add_buffer: None,
            remove_buffer: Some(on_stream_remove_buffer),
            process: Some(on_stream_process),
            drained: None,
            command: None,
            trigger_done: None,
        };
        let mut hook = SpaHook::default();
        let state_ptr: *mut PwStreamState = &mut *state;
        (pw.pw_stream_add_listener)(stream, &mut hook, &events, state_ptr.cast());

        let param_ptrs = [
            dmabuf_pod.as_ptr().cast::<SpaPod>(),
            shm_pod.as_ptr().cast::<SpaPod>(),
        ];
        let rc = (pw.pw_stream_connect)(
            stream,
            SPA_DIRECTION_INPUT,
            primary_stream.node_id,
            PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS,
            param_ptrs.as_ptr(),
            param_ptrs.len() as u32,
        );
        if rc < 0 {
            (pw.pw_stream_destroy)(stream);
            (pw.pw_core_disconnect)(core);
            (pw.pw_context_destroy)(context);
            (pw.pw_thread_loop_destroy)(thread_loop);
            return Err(format!("pw_stream_connect failed ({rc})"));
        }

        if (pw.pw_thread_loop_start)(thread_loop) < 0 {
            (pw.pw_stream_disconnect)(stream);
            (pw.pw_stream_destroy)(stream);
            (pw.pw_core_disconnect)(core);
            (pw.pw_context_destroy)(context);
            (pw.pw_thread_loop_destroy)(thread_loop);
            return Err("pw_thread_loop_start failed".to_owned());
        }

        while !stop.load(Ordering::Acquire) && !failed.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(50));
        }

        // Clean teardown: lock loop, destroy stream/core/context, stop loop, close portal.
        (pw.pw_thread_loop_lock)(thread_loop);
        state.clear_dmabuf_cache();
        let _ = (pw.pw_stream_disconnect)(stream);
        (pw.pw_stream_destroy)(stream);
        let _ = (pw.pw_core_disconnect)(core);
        (pw.pw_context_destroy)(context);
        (pw.pw_thread_loop_unlock)(thread_loop);
        (pw.pw_thread_loop_stop)(thread_loop);
        (pw.pw_thread_loop_destroy)(thread_loop);
        drop(state);
    }

    dbus.close_session();
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_request_path_derives_valid_dbus_object_path() {
        assert_eq!(
            portal_request_path(":1.42", "snailxr_cs_1").unwrap(),
            "/org/freedesktop/portal/desktop/request/1_42/snailxr_cs_1"
        );
        assert_eq!(
            portal_request_path(":1.908", "token_99").unwrap(),
            "/org/freedesktop/portal/desktop/request/1_908/token_99"
        );
        assert!(portal_request_path("", "tok").is_err());
        assert!(portal_request_path(":1.42", "").is_err());
        assert!(portal_request_path(":1.42", "bad/token").is_err());
    }

    #[test]
    fn portal_stream_info_maps_to_output_info() {
        let stream =
            build_portal_stream_info(57, Some((2_560, 1_440)), Some((1_920, 0)), Some("DP-2"))
                .unwrap();
        assert_eq!(stream.node_id, 57);
        assert_eq!(stream.name, "DP-2");
        assert_eq!(stream.position, Some((1_920, 0)));
        let out = stream.to_output_info(144_000);
        assert_eq!(out.crtc_id, 57);
        assert_eq!(out.name, "DP-2");
        assert_eq!((out.width, out.height), (2_560, 1_440));
        assert_eq!(out.refresh_millihz, 144_000);
        assert!(out.active);

        let fallback = build_portal_stream_info(91, None, None, None).unwrap();
        assert_eq!(fallback.name, "PipeWire-91");
        assert_eq!((fallback.width, fallback.height), (1_920, 1_080));
        assert!(build_portal_stream_info(0, Some((1920, 1080)), None, None).is_err());
    }

    #[test]
    fn spa_video_formats_round_trip_with_drm_fourcc() {
        for (spa, code) in [
            (SPA_VIDEO_FORMAT_BGRX, b"XR24"),
            (SPA_VIDEO_FORMAT_BGRA, b"AR24"),
            (SPA_VIDEO_FORMAT_RGBX, b"XB24"),
            (SPA_VIDEO_FORMAT_RGBA, b"AB24"),
            (SPA_VIDEO_FORMAT_XRGB_210LE, b"XR30"),
            (SPA_VIDEO_FORMAT_ARGB_210LE, b"AR30"),
            (SPA_VIDEO_FORMAT_XBGR_210LE, b"XB30"),
            (SPA_VIDEO_FORMAT_ABGR_210LE, b"AB30"),
        ] {
            let drm = spa_video_format_to_drm_fourcc(spa).unwrap();
            assert_eq!(drm, u32::from_le_bytes(*code));
            assert_eq!(drm_fourcc_to_spa_video_format(drm), Some(spa));
        }
        assert_eq!(spa_video_format_to_drm_fourcc(999), None);
    }

    #[test]
    fn spa_pod_video_format_round_trips_dmabuf_and_shm() {
        let ccs_mod = 0x0100_0000_0000_000b_u64;
        let pod = build_video_enum_format_pod(
            &[SPA_VIDEO_FORMAT_BGRX, SPA_VIDEO_FORMAT_BGRA],
            Some(&[ccs_mod, DRM_FORMAT_MOD_LINEAR]),
            true,
            120,
        );
        assert_eq!(pod.len() % 8, 0);
        let parsed = parse_spa_video_format_pod(&pod).unwrap();
        assert_eq!(parsed.spa_format, SPA_VIDEO_FORMAT_BGRX);
        assert_eq!(parsed.drm_format, u32::from_le_bytes(*b"XR24"));
        assert_eq!((parsed.width, parsed.height), (1_920, 1_080));
        assert_eq!(parsed.modifier, Some(ccs_mod));
        assert!(parsed.modifier_dont_fixate);
        assert_eq!(
            parsed.candidate_modifiers,
            vec![ccs_mod, DRM_FORMAT_MOD_LINEAR]
        );
        assert_eq!(parsed.refresh_millihz(), 120_000);

        // Fixation chooses a GPU-supported modifier, else LINEAR.
        assert_eq!(
            select_fixated_modifier(&parsed.candidate_modifiers, &[DRM_FORMAT_MOD_LINEAR]),
            Some(DRM_FORMAT_MOD_LINEAR)
        );
        assert_eq!(
            select_fixated_modifier(&parsed.candidate_modifiers, &[ccs_mod]),
            Some(ccs_mod)
        );

        // SHM format omits modifier completely.
        let shm_pod = build_video_enum_format_pod(&[SPA_VIDEO_FORMAT_RGBA], None, false, 60);
        let shm_parsed = parse_spa_video_format_pod(&shm_pod).unwrap();
        assert_eq!(shm_parsed.drm_format, u32::from_le_bytes(*b"AB24"));
        assert_eq!(shm_parsed.modifier, None);
        assert!(!shm_parsed.modifier_dont_fixate);
    }

    #[test]
    fn map_pipewire_buffer_handles_single_and_multiplane_dmabuf() {
        let format = ParsedSpaVideoFormat {
            spa_format: SPA_VIDEO_FORMAT_BGRX,
            drm_format: u32::from_le_bytes(*b"XR24"),
            width: 2_560,
            height: 1_440,
            modifier: Some(0x0100_0000_0000_000c),
            modifier_dont_fixate: false,
            candidate_modifiers: vec![0x0100_0000_0000_000c],
            framerate_num: 144,
            framerate_den: 1,
        };
        let planes = [
            PipeWirePlaneDesc {
                data_type: SPA_DATA_DMA_BUF,
                fd: 17,
                map_offset: 0,
                max_size: 15_000_000,
                chunk_offset: 0,
                chunk_size: 14_745_600,
                chunk_stride: 10_240,
                chunk_flags: 0,
            },
            PipeWirePlaneDesc {
                data_type: SPA_DATA_DMA_BUF,
                fd: 17,
                map_offset: 0,
                max_size: 15_000_000,
                chunk_offset: 14_745_600,
                chunk_size: 254_400,
                chunk_stride: 512,
                chunk_flags: 0,
            },
        ];
        let mapped =
            map_pipewire_buffer(42, &format, &planes, Some([10, 20, 2_000, 1_000])).unwrap();
        match mapped {
            PipeWireBufferMapping::DmaBuf {
                info,
                primary_fd,
                crop,
            } => {
                assert_eq!(primary_fd, 17);
                assert_eq!(info.buffer_id, 42);
                assert_eq!(info.drm_format, u32::from_le_bytes(*b"XR24"));
                assert_eq!(info.modifier, 0x0100_0000_0000_000c);
                assert_eq!(info.plane_count, 2);
                assert_eq!(info.offsets, [0, 14_745_600, 0, 0]);
                assert_eq!(info.pitches, [10_240, 512, 0, 0]);
                assert_eq!(info.size, 15_000_000);
                assert_eq!(crop, [10, 20, 2_000, 1_000]);
            }
            other => panic!("expected DmaBuf, got {other:?}"),
        }

        // Corrupted DMA-BUF chunk is rejected.
        let mut corrupted = planes[0];
        corrupted.chunk_flags = SPA_CHUNK_FLAG_CORRUPTED;
        assert!(map_pipewire_buffer(42, &format, &[corrupted], None).is_err());
    }

    #[test]
    fn map_pipewire_buffer_handles_shm_memfd_and_memptr_fallback() {
        let format = ParsedSpaVideoFormat {
            spa_format: SPA_VIDEO_FORMAT_BGRA,
            drm_format: u32::from_le_bytes(*b"AR24"),
            width: 1_280,
            height: 720,
            modifier: None,
            modifier_dont_fixate: false,
            candidate_modifiers: Vec::new(),
            framerate_num: 60,
            framerate_den: 1,
        };
        for (data_type, fd, expected_fd) in [
            (SPA_DATA_MEM_FD, 23, Some(23)),
            (SPA_DATA_MEM_PTR, -1, None),
        ] {
            let plane = PipeWirePlaneDesc {
                data_type,
                fd,
                map_offset: 0,
                max_size: 4_000_000,
                chunk_offset: 64,
                chunk_size: 5_184 * 720,
                chunk_stride: 5_184,
                chunk_flags: 0,
            };
            let mapped = map_pipewire_buffer(1, &format, &[plane], None).unwrap();
            match mapped {
                PipeWireBufferMapping::Shm {
                    data_type: dt,
                    fd: out_fd,
                    width,
                    height,
                    drm_format,
                    offset,
                    size,
                    stride,
                    crop,
                } => {
                    assert_eq!(dt, data_type);
                    assert_eq!(out_fd, expected_fd);
                    assert_eq!((width, height), (1_280, 720));
                    assert_eq!(drm_format, u32::from_le_bytes(*b"AR24"));
                    assert_eq!(offset, 64);
                    assert_eq!(stride, 5_184);
                    assert_eq!(size, 5_184 * 720);
                    assert_eq!(crop, [0, 0, 1_280, 720]);
                }
                other => panic!("expected Shm, got {other:?}"),
            }
        }

        // Truncated SHM chunk is rejected.
        let truncated = PipeWirePlaneDesc {
            data_type: SPA_DATA_MEM_PTR,
            fd: -1,
            map_offset: 0,
            max_size: 100,
            chunk_offset: 0,
            chunk_size: 100,
            chunk_stride: 5_120,
            chunk_flags: 0,
        };
        assert!(map_pipewire_buffer(1, &format, &[truncated], None).is_err());
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn ffi_abi_struct_sizes_match_linux_64bit_headers() {
        assert_eq!(std::mem::size_of::<DBusError>(), 32);
        assert_eq!(std::mem::size_of::<DBusMessageIter>(), 72);
        assert_eq!(std::mem::size_of::<PwStreamEvents>(), 96);
        assert_eq!(std::mem::size_of::<SpaHook>(), 48);
        assert_eq!(std::mem::size_of::<PwBuffer>(), 40);
        assert_eq!(std::mem::size_of::<SpaBuffer>(), 24);
        assert_eq!(std::mem::size_of::<SpaData>(), 40);
        assert_eq!(std::mem::size_of::<SpaChunk>(), 16);
        assert_eq!(std::mem::size_of::<SpaMeta>(), 16);
        assert_eq!(std::mem::size_of::<SpaMetaRegion>(), 16);
    }
}

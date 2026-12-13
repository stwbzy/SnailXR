//! The few Direct3D 11 calls the receiver makes, declared by hand: create our
//! own device, open the sender's shared texture, copy it into CPU-readable
//! staging textures and map them. Inside Proton the DLL is DXVK.
//!
//! COM methods are called through their vtable slot. The slot numbers and the
//! struct layouts are checked against mingw-w64's d3d11.h by build.rs
//! (check/abi_check.c); keep both files in step.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr;

type Hresult = i32;
type Raw = *mut c_void;

mod slot {
    pub const RELEASE: usize = 2;
    pub const DEVICE_CREATE_TEXTURE2D: usize = 5;
    pub const DEVICE_OPEN_SHARED_RESOURCE: usize = 28;
    pub const DEVICE_GET_FEATURE_LEVEL: usize = 37;
    pub const CONTEXT_MAP: usize = 14;
    pub const CONTEXT_UNMAP: usize = 15;
    pub const CONTEXT_COPY_RESOURCE: usize = 47;
    pub const CONTEXT_FLUSH: usize = 111;
    pub const TEXTURE2D_GET_DESC: usize = 10;
}

const DRIVER_TYPE_HARDWARE: u32 = 1;
const CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const SDK_VERSION: u32 = 7;
const USAGE_STAGING: u32 = 3;
const CPU_ACCESS_READ: u32 = 0x20000;
const MAP_READ: u32 = 1;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// IID_ID3D11Texture2D, 6f15aaf2-d208-4e89-9ab4-489535d34f9c.
const IID_TEXTURE2D: Guid = Guid {
    data1: 0x6f15_aaf2,
    data2: 0xd208,
    data3: 0x4e89,
    data4: [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Texture2dDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
}

#[repr(C)]
struct MappedSubresource {
    data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

const _: () = assert!(std::mem::size_of::<Texture2dDesc>() == 44);
const _: () = assert!(std::mem::offset_of!(Texture2dDesc, format) == 16);
const _: () = assert!(std::mem::offset_of!(Texture2dDesc, usage) == 28);
const _: () = assert!(std::mem::size_of::<MappedSubresource>() == 16);
const _: () = assert!(std::mem::offset_of!(MappedSubresource, row_pitch) == 8);

#[link(name = "d3d11")]
extern "system" {
    fn D3D11CreateDevice(
        adapter: Raw,
        driver_type: u32,
        software: Raw,
        flags: u32,
        feature_levels: *const u32,
        feature_level_count: u32,
        sdk_version: u32,
        device: *mut Raw,
        feature_level: *mut u32,
        context: *mut Raw,
    ) -> Hresult;
}

fn check(what: &str, hr: Hresult) -> Result<(), String> {
    if hr < 0 {
        Err(format!("{what} failed, HRESULT 0x{:08x}", hr as u32))
    } else {
        Ok(())
    }
}

/// An owned COM interface pointer, released on drop.
struct Com(Raw);

impl Com {
    fn new(raw: Raw, what: &str) -> Result<Self, String> {
        if raw.is_null() {
            Err(format!("{what} returned no object"))
        } else {
            Ok(Self(raw))
        }
    }

    /// The function pointer in vtable slot `slot`.
    ///
    /// SAFETY: the caller casts it to the exact signature of that method of the
    /// interface `self` points to.
    unsafe fn method(&self, slot: usize) -> *const c_void {
        let vtbl = *(self.0 as *const *const *const c_void);
        *vtbl.add(slot)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: slot 2 of every COM interface is IUnknown::Release, and this
        // wrapper owns exactly one reference.
        unsafe {
            let release: unsafe extern "system" fn(Raw) -> u32 =
                transmute(self.method(slot::RELEASE));
            release(self.0);
        }
    }
}

pub struct Device(Com);
pub struct Context(Com);
pub struct Texture(Com);

/// Creates a hardware device of our own (not the game's), with BGRA support.
pub fn create_device() -> Result<(Device, Context), String> {
    let mut device: Raw = ptr::null_mut();
    let mut context: Raw = ptr::null_mut();
    let mut level = 0u32;
    // SAFETY: all out-pointers point to locals; no adapter, no level list.
    let hr = unsafe {
        D3D11CreateDevice(
            ptr::null_mut(),
            DRIVER_TYPE_HARDWARE,
            ptr::null_mut(),
            CREATE_DEVICE_BGRA_SUPPORT,
            ptr::null(),
            0,
            SDK_VERSION,
            &mut device,
            &mut level,
            &mut context,
        )
    };
    check("D3D11CreateDevice", hr)?;
    // Wrap both before any early return so neither leaks.
    let device = Com::new(device, "D3D11CreateDevice (device)");
    let context = Com::new(context, "D3D11CreateDevice (context)");
    Ok((Device(device?), Context(context?)))
}

impl Device {
    pub fn feature_level(&self) -> u32 {
        // SAFETY: slot 37 is ID3D11Device::GetFeatureLevel(this) -> D3D_FEATURE_LEVEL.
        unsafe {
            let f: unsafe extern "system" fn(Raw) -> u32 =
                transmute(self.0.method(slot::DEVICE_GET_FEATURE_LEVEL));
            f(self.0 .0)
        }
    }

    /// Opens a legacy (non-NT) shared texture handle published by a sender.
    pub fn open_shared_texture(&self, handle: isize) -> Result<Texture, String> {
        let mut out: Raw = ptr::null_mut();
        // SAFETY: slot 28 is ID3D11Device::OpenSharedResource(this, HANDLE,
        // REFIID, void**); the IID is ID3D11Texture2D and `out` is a local.
        let hr = unsafe {
            let f: unsafe extern "system" fn(Raw, isize, *const Guid, *mut Raw) -> Hresult =
                transmute(self.0.method(slot::DEVICE_OPEN_SHARED_RESOURCE));
            f(self.0 .0, handle, &IID_TEXTURE2D, &mut out)
        };
        check("OpenSharedResource", hr)?;
        Ok(Texture(Com::new(out, "OpenSharedResource")?))
    }

    /// A CPU-readable copy target with the size and format of `source`.
    pub fn create_staging(&self, source: &Texture2dDesc) -> Result<Texture, String> {
        let desc = Texture2dDesc {
            width: source.width,
            height: source.height,
            mip_levels: 1,
            array_size: 1,
            format: source.format,
            sample_count: 1,
            sample_quality: 0,
            usage: USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: CPU_ACCESS_READ,
            misc_flags: 0,
        };
        let mut out: Raw = ptr::null_mut();
        // SAFETY: slot 5 is ID3D11Device::CreateTexture2D(this, desc*,
        // initial_data*, texture**); no initial data.
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                Raw,
                *const Texture2dDesc,
                *const c_void,
                *mut Raw,
            ) -> Hresult = transmute(self.0.method(slot::DEVICE_CREATE_TEXTURE2D));
            f(self.0 .0, &desc, ptr::null(), &mut out)
        };
        check("CreateTexture2D (staging)", hr)?;
        Ok(Texture(Com::new(out, "CreateTexture2D")?))
    }
}

impl Texture {
    pub fn desc(&self) -> Texture2dDesc {
        let mut desc = Texture2dDesc::default();
        // SAFETY: slot 10 is ID3D11Texture2D::GetDesc(this, desc*).
        unsafe {
            let f: unsafe extern "system" fn(Raw, *mut Texture2dDesc) =
                transmute(self.0.method(slot::TEXTURE2D_GET_DESC));
            f(self.0 .0, &mut desc);
        }
        desc
    }
}

/// A mapped staging texture; unmapped on drop.
pub struct Mapped<'a> {
    context: &'a Context,
    texture: &'a Texture,
    data: *const u8,
    pub row_pitch: usize,
    len: usize,
}

impl Mapped<'_> {
    /// The mapped rows: `height` rows of `row_pitch` bytes, the last one
    /// possibly only `width * bpp` long.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: Map returned `data` valid for reading `len` bytes until Unmap,
        // which only happens when `self` is dropped.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        // SAFETY: slot 15 is ID3D11DeviceContext::Unmap(this, resource*, subresource).
        unsafe {
            let f: unsafe extern "system" fn(Raw, Raw, u32) =
                transmute(self.context.0.method(slot::CONTEXT_UNMAP));
            f(self.context.0 .0, self.texture.0 .0, 0);
        }
    }
}

impl Context {
    /// Queues a GPU copy of `source` into `target` (same size and format).
    pub fn copy(&self, target: &Texture, source: &Texture) {
        // SAFETY: slot 47 is ID3D11DeviceContext::CopyResource(this, dst*, src*).
        unsafe {
            let f: unsafe extern "system" fn(Raw, Raw, Raw) =
                transmute(self.0.method(slot::CONTEXT_COPY_RESOURCE));
            f(self.0 .0, target.0 .0, source.0 .0);
        }
    }

    pub fn flush(&self) {
        // SAFETY: slot 111 is ID3D11DeviceContext::Flush(this).
        unsafe {
            let f: unsafe extern "system" fn(Raw) = transmute(self.0.method(slot::CONTEXT_FLUSH));
            f(self.0 .0);
        }
    }

    /// Maps a staging texture for reading, waiting for its copy to finish.
    /// `bpp` and the texture's size bound the readable length.
    pub fn map_read<'a>(&'a self, texture: &'a Texture, bpp: usize) -> Result<Mapped<'a>, String> {
        let desc = texture.desc();
        let mut mapped = MappedSubresource {
            data: ptr::null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        };
        // SAFETY: slot 14 is ID3D11DeviceContext::Map(this, resource*,
        // subresource, map_type, flags, mapped*); `mapped` is a local.
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                Raw,
                Raw,
                u32,
                u32,
                u32,
                *mut MappedSubresource,
            ) -> Hresult = transmute(self.0.method(slot::CONTEXT_MAP));
            f(self.0 .0, texture.0 .0, 0, MAP_READ, 0, &mut mapped)
        };
        check("Map", hr)?;
        let row_pitch = mapped.row_pitch as usize;
        let (w, h) = (desc.width as usize, desc.height as usize);
        // Built before the checks so an unusable mapping is still unmapped.
        let mut guard = Mapped {
            context: self,
            texture,
            data: mapped.data.cast(),
            row_pitch,
            len: 0,
        };
        if mapped.data.is_null() || h == 0 || row_pitch < w * bpp {
            return Err(format!(
                "Map returned an unusable layout (pitch {row_pitch}, {w}x{h})"
            ));
        }
        guard.len = row_pitch * (h - 1) + w * bpp;
        Ok(guard)
    }
}

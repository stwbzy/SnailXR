//! The kernel32 calls of the helper.
//!
//! - [`SharedView`]: read-only views of the Spout sender's named shared memory,
//!   opened with `FILE_MAP_READ` only. The helper never writes to the game's
//!   shared memory, never creates a named mapping and never takes the Spout
//!   mutexes.
//! - [`SlotView`]: a read-write view of one ring slot, a file the bridge created
//!   in `/dev/shm` for this helper alone.

#![allow(unsafe_code)]

use std::ffi::{c_void, CString};
use std::ptr;

type Handle = *mut c_void;

const FILE_MAP_WRITE: u32 = 2;
const FILE_MAP_READ: u32 = 4;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ_WRITE: u32 = 1 | 2;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const PAGE_READWRITE: u32 = 4;
const INVALID_HANDLE_VALUE: Handle = -1_isize as Handle;

#[repr(C)]
struct MemoryBasicInformation {
    base_address: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

// Checked against mingw-w64 in check/abi_check.c as well.
const _: () = assert!(std::mem::size_of::<MemoryBasicInformation>() == 48);
const _: () = assert!(std::mem::offset_of!(MemoryBasicInformation, region_size) == 24);

#[link(name = "kernel32")]
extern "system" {
    fn OpenFileMappingA(desired_access: u32, inherit: i32, name: *const u8) -> Handle;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CreateFileMappingW(
        file: Handle,
        security: *mut c_void,
        protect: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(
        mapping: Handle,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        bytes: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn VirtualQuery(
        address: *const c_void,
        info: *mut MemoryBasicInformation,
        length: usize,
    ) -> usize;
}

fn last_error() -> u32 {
    // SAFETY: no arguments; reads the calling thread's last-error value.
    unsafe { GetLastError() }
}

/// A read-only view of a named file mapping. Unmapped and closed on drop.
pub struct SharedView {
    mapping: Handle,
    base: *const u8,
    len: usize,
}

impl SharedView {
    /// Opens `name` for reading. `len` limits the view; `None` maps it whole
    /// and takes the length from the region the system reports.
    pub fn open_read(name: &str, len: Option<usize>) -> Result<Self, String> {
        let c_name = CString::new(name).map_err(|_| format!("name {name:?} has a NUL byte"))?;
        // SAFETY: `c_name` is a valid NUL-terminated string for the call.
        let mapping = unsafe { OpenFileMappingA(FILE_MAP_READ, 0, c_name.as_ptr().cast()) };
        if mapping.is_null() {
            return Err(format!(
                "OpenFileMapping({name}) failed, error {}",
                last_error()
            ));
        }
        // SAFETY: `mapping` is a valid handle opened above with read access.
        let base = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len.unwrap_or(0)) };
        if base.is_null() {
            let error = last_error();
            // SAFETY: `mapping` is ours and not used after this.
            unsafe { CloseHandle(mapping) };
            return Err(format!("MapViewOfFile({name}) failed, error {error}"));
        }
        let len = match len {
            // A requested length was mapped exactly (the call fails if the
            // mapping is smaller).
            Some(len) => len,
            None => region_size(base),
        };
        Ok(Self {
            mapping,
            base: base.cast(),
            len,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// A copy of the first `n` bytes (at most the view's length). The sender
    /// may write at any time, so the bytes are read volatile.
    pub fn read(&self, n: usize) -> Vec<u8> {
        let n = n.min(self.len);
        // SAFETY: `base..base + n` lies inside the mapped, readable view, which
        // stays mapped while `self` lives.
        (0..n)
            .map(|i| unsafe { ptr::read_volatile(self.base.add(i)) })
            .collect()
    }
}

impl Drop for SharedView {
    fn drop(&mut self) {
        // SAFETY: both were obtained in `open_read` and are released once.
        unsafe {
            UnmapViewOfFile(self.base.cast());
            CloseHandle(self.mapping);
        }
    }
}

fn region_size(base: *const c_void) -> usize {
    let mut info = MemoryBasicInformation {
        base_address: ptr::null_mut(),
        allocation_base: ptr::null_mut(),
        allocation_protect: 0,
        partition_id: 0,
        region_size: 0,
        state: 0,
        protect: 0,
        kind: 0,
    };
    // SAFETY: `base` is a mapped address and `info` is a writable struct of the
    // size passed.
    let got = unsafe {
        VirtualQuery(
            base,
            &mut info,
            std::mem::size_of::<MemoryBasicInformation>(),
        )
    };
    if got == 0 {
        0
    } else {
        info.region_size
    }
}

/// A read-write view of one ring slot file. Unmapped and closed on drop.
pub struct SlotView {
    file: Handle,
    mapping: Handle,
    base: *mut u8,
    len: usize,
}

impl SlotView {
    /// Opens the existing file at the Wine path `path` and maps its first `len`
    /// bytes for writing.
    pub fn open(path: &str, len: usize) -> Result<Self, String> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path; no security
        // attributes or template.
        let file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ_WRITE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if file == INVALID_HANDLE_VALUE || file.is_null() {
            return Err(format!("CreateFile({path}) failed, error {}", last_error()));
        }
        // SAFETY: `file` is a valid handle opened read-write; the mapping takes
        // the file's size (the bridge sized it) and has no name.
        let mapping =
            unsafe { CreateFileMappingW(file, ptr::null_mut(), PAGE_READWRITE, 0, 0, ptr::null()) };
        if mapping.is_null() {
            let error = last_error();
            // SAFETY: `file` is ours and not used after this.
            unsafe { CloseHandle(file) };
            return Err(format!("CreateFileMapping({path}) failed, error {error}"));
        }
        // SAFETY: `mapping` is a valid read-write section of at least `len`
        // bytes, or the call fails.
        let base = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, len) };
        if base.is_null() {
            let error = last_error();
            // SAFETY: both handles are ours and not used after this.
            unsafe {
                CloseHandle(mapping);
                CloseHandle(file);
            }
            return Err(format!("MapViewOfFile({path}) failed, error {error}"));
        }
        Ok(Self {
            file,
            mapping,
            base: base.cast(),
            len,
        })
    }

    /// The slot's bytes. Only written while the slot is free, so no reader is
    /// looking at them (the channel's ownership rule).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `base..base + len` is a writable view that stays mapped while
        // `self` lives, and `&mut self` makes this the only slice of it here.
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len) }
    }
}

impl Drop for SlotView {
    fn drop(&mut self) {
        // SAFETY: all three were obtained in `open` and are released once.
        unsafe {
            UnmapViewOfFile(self.base.cast());
            CloseHandle(self.mapping);
            CloseHandle(self.file);
        }
    }
}

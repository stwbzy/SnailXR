//! Read-only views of named shared memory (kernel32), the way any Spout
//! receiver reads the sender list and a sender's texture description.
//!
//! The views are opened with `FILE_MAP_READ` only: this program never writes
//! to the game's shared memory, never creates a mapping and never takes the
//! Spout mutexes.

#![allow(unsafe_code)]

use std::ffi::{c_void, CString};
use std::ptr;

type Handle = *mut c_void;

const FILE_MAP_READ: u32 = 4;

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

pub fn last_error() -> u32 {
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
        // SAFETY: `base` is a mapped address and `info` is a writable struct
        // of the size passed.
        let got = unsafe {
            VirtualQuery(
                base,
                &mut info,
                std::mem::size_of::<MemoryBasicInformation>(),
            )
        };
        // A requested length was mapped exactly (the call fails if the mapping
        // is smaller); a whole-mapping view takes the region size.
        let region = if got == 0 { 0 } else { info.region_size };
        let len = len.unwrap_or(region);
        Ok(Self {
            mapping,
            base: base.cast(),
            len,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// A copy of the first `n` bytes (at most the view's length). The other
    /// process may write at any time, so the bytes are read volatile and the
    /// copy is what the caller works on.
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

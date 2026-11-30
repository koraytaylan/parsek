//! Operating-system calls that have no safe equivalent in `std`.
//!
//! This is the crate's only `unsafe` code: one call per platform to learn the
//! amount of physical memory without adding a dependency. Each block is a
//! single FFI call with a locally owned out-parameter.

#![allow(unsafe_code, reason = "FFI to read the amount of physical memory; see module docs")]

/// Physical memory in bytes, or `None` when the OS refuses to say.
#[cfg(target_os = "macos")]
pub(crate) fn physical_memory() -> Option<u64> {
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    let mut value: u64 = 0;
    let mut len = size_of::<u64>();
    // SAFETY: the name is a NUL-terminated literal; `value` and `len` are live
    // locals whose sizes match the lengths passed (`hw.memsize` is a 64-bit
    // integer); no new value is set (`newp` null, `newlen` 0).
    let status = unsafe {
        sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut value).cast::<c_void>(),
            &raw mut len,
            ptr::null_mut(),
            0,
        )
    };
    (status == 0 && len == size_of::<u64>() && value > 0).then_some(value)
}

/// Physical memory in bytes, or `None` when the OS refuses to say.
#[cfg(windows)]
pub(crate) fn physical_memory() -> Option<u64> {
    /// Layout of the Win32 `MEMORYSTATUSEX` structure.
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        length: u32::try_from(size_of::<MemoryStatusEx>()).ok()?,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: `status` is a live, correctly laid out `MEMORYSTATUSEX` whose
    // `dwLength` field is initialised as the API requires; the call only
    // writes within it.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    (ok != 0 && status.total_phys > 0).then_some(status.total_phys)
}

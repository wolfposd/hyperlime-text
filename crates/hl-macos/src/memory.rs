//! The process's physical memory footprint, the figure Activity Monitor
//! shows as "Memory" (`phys_footprint`): resident and compressed pages plus
//! GPU allocations made through Metal, but not shared library pages.
//!
//! Read with `proc_pid_rusage` (libproc, part of libSystem); the machine's
//! RAM with `sysctlbyname("hw.memsize")`.
#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_void};

/// `RUSAGE_INFO_V0` from `<sys/resource.h>`.
const RUSAGE_INFO_V0: c_int = 0;

/// `struct rusage_info_v0` from `<sys/resource.h>`.
#[repr(C)]
#[derive(Default)]
struct RusageInfoV0 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    proc_start_abstime: u64,
    proc_exit_abstime: u64,
}

unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut RusageInfoV0) -> c_int;
    fn sysctlbyname(
        name: *const c_char,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *mut c_void,
        newlen: usize,
    ) -> c_int;
}

/// The machine's physical RAM in bytes, or `None` if the call fails.
pub(crate) fn total_ram() -> Option<u64> {
    let mut bytes: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: the name is a NUL-terminated C string; `hw.memsize` is a
    // 64-bit integer, and `bytes`/`len` describe a writable buffer of
    // exactly that size. Nothing is written (`newp` is null).
    let rc = unsafe {
        sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut bytes).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == std::mem::size_of::<u64>() && bytes > 0).then_some(bytes)
}

/// The footprint of this process in bytes, or `None` if the call fails.
pub(crate) fn phys_footprint() -> Option<u64> {
    let pid = c_int::try_from(std::process::id()).ok()?;
    let mut info = RusageInfoV0::default();
    // SAFETY: `info` is a valid, writable `rusage_info_v0` (same layout as
    // the C struct), and flavor `RUSAGE_INFO_V0` makes the kernel write
    // exactly that struct and nothing more.
    let rc = unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V0, &mut info) };
    (rc == 0).then_some(info.phys_footprint)
}

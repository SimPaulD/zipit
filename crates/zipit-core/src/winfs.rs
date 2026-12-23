//! Every direct Windows API call in the engine lives here.

use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub const READONLY: u32 = 0x1;
pub const HIDDEN: u32 = 0x2;

/// Physical memory in bytes, or 4 GB if Windows won't say.
pub fn total_ram() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a valid, writable MEMORYSTATUSEX with its length set.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 { status.ullTotalPhys } else { 4 << 30 }
}

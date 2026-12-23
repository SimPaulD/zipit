//! Which app opens archives by default. Windows lets only the user choose that.

use std::ptr;

use windows_core::w;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

/// zipit's own page in Windows' settings.
pub const PAGE: &str = "ms-settings:defaultapps?registeredAppUser=zipit";

/// Whether the installer has told Windows what zipit can open. Without that, zipit has no
/// page in Windows' settings.
pub fn registered() -> bool {
    let (key, name) = (w!(r"Software\RegisteredApplications"), w!("zipit"));
    // SAFETY: both texts end with a zero, and nothing is written anywhere.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    result == ERROR_SUCCESS
}

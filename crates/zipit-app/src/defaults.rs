//! Which app opens archives by default. Windows lets only the user choose that.

use std::ptr;

use windows_core::w;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentApplicationUserModelId;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

/// Windows' name for the app if it runs from the package of the Microsoft Store.
pub fn app_id() -> Option<String> {
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    // SAFETY: Windows is told how much room there is.
    let result = unsafe { GetCurrentApplicationUserModelId(&mut length, name.as_mut_ptr()) };
    // The length includes a zero at the end.
    let name = name.get(..(length as usize).checked_sub(1)?)?;
    (result == ERROR_SUCCESS).then(|| String::from_utf16_lossy(name))
}

/// zipit's own page in Windows' settings.
pub fn page(app_id: Option<&str>) -> String {
    let Some(id) = app_id else {
        return "ms-settings:defaultapps?registeredAppUser=zipit".into();
    };
    let mut page = String::from("ms-settings:defaultapps?registeredAUMID=");
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            page.push(byte.into());
        } else {
            page.push_str(&format!("%{byte:02X}"));
        }
    }
    page
}

/// Whether the installer or the package has told Windows what zipit can open. Without that, zipit has no
/// page in Windows' settings.
pub fn registered() -> bool {
    if app_id().is_some() {
        return true;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_depends_on_how_zipit_was_installed() {
        assert_eq!(page(None), "ms-settings:defaultapps?registeredAppUser=zipit");
        let page = page(Some("a.b_c!zipit"));
        assert_eq!(page, "ms-settings:defaultapps?registeredAUMID=a.b_c%21zipit");
    }

    #[test]
    fn tests_are_not_in_a_package() {
        assert_eq!(app_id(), None);
    }
}

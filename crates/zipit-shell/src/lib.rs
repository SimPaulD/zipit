//! The right-click menu of the version in the Microsoft Store. There the installer can't
//! write entries into the registry, so Windows asks this library for them.

pub mod command;
pub mod list;
pub mod menu;

use std::ffi::c_void;
use std::ptr;

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Shell::IExplorerCommand;
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

/// The menu's number, which is also in the package's manifest.
pub const MENU: GUID = GUID::from_u128(0x6f0b7f0e_3c0d_4f6e_9a55_7d1c2b84e913);

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        wanted: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let menu: IExplorerCommand = command::Menu.into();
        // SAFETY: both pointers come from Windows, as for every such call.
        unsafe { menu.query(wanted, out).ok() }
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Windows calls this to get the menu.
///
/// # Safety
/// All three have to be valid pointers, as Windows promises.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    wanted: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || wanted.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: none of them is null, and the caller promises the rest.
    unsafe {
        out.write(ptr::null_mut());
        if *class != MENU {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        IClassFactory::from(Factory).query(wanted, out)
    }
}

/// The library stays until its process ends, which Windows does soon after the last use.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

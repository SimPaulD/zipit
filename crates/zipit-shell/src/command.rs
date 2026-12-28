//! The menu as Explorer sees it: one entry "zipit" that opens a list.
//!
//! All of this runs in a process of Windows. A panic there would end more than this menu, so
//! every function catches it.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;

use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, E_POINTER, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand,
    IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW,
    SIGDN_FILESYSPATH,
};
use windows_core::{BOOL, GUID, HRESULT, HSTRING, PCWSTR, PWSTR, Ref, Result, implement};

use crate::list;
use crate::menu::{ENTRIES, Entry, Item, entries};

/// To find out which entries fit, this many of the selected files are enough. Explorer waits.
const LOOKED_AT: u32 = 200;

fn guard<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

/// The selected files, or nothing if one of them isn't a file or folder on a drive.
fn selected(array: &Ref<IShellItemArray>, most: u32) -> Option<Vec<Item>> {
    let array = array.as_ref()?;
    // SAFETY: Windows owns the array for as long as the call lasts, and what it returns is
    // checked. The name is copied before it is freed.
    unsafe {
        let count = array.GetCount().ok()?.min(most);
        let item = |n| {
            let item = array.GetItemAt(n).ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = OsString::from_wide(name.as_wide()).into();
            CoTaskMemFree(Some(name.0.cast()));
            let kind = item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM).ok()?;
            // For Explorer, a .zip is a folder too.
            let is_folder = kind.contains(SFGAO_FOLDER) && !kind.contains(SFGAO_STREAM);
            Some(Item { path, is_folder })
        };
        (0..count).map(item).collect()
    }
}

fn text(text: &str) -> Result<PWSTR> {
    // SAFETY: the text ends with a zero. Explorer frees the copy.
    unsafe { SHStrDupW(&HSTRING::from(text)) }
}

/// The app, which is beside this library.
fn program() -> Result<PathBuf> {
    if cfg!(debug_assertions)
        && let Some(other) = std::env::var_os("ZIPIT_SHELL_PROGRAM")
    {
        return Ok(other.into());
    }
    let mut module = HMODULE::default();
    let mut name = vec![0; 32_768];
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: The address is one of this library's own functions, and Windows is told how long
    // `name` is.
    let length = unsafe {
        GetModuleHandleExW(flags, PCWSTR(program as *const u16), &mut module)?;
        GetModuleFileNameW(Some(module), &mut name)
    };
    let library = PathBuf::from(OsString::from_wide(&name[..length as usize]));
    Ok(library.with_file_name("zipit-app.exe"))
}

fn run(entry: &Entry, selection: Vec<Item>) -> Result<()> {
    if selection.is_empty() {
        return Ok(());
    }
    let paths: Vec<_> = selection.into_iter().map(|item| item.path).collect();
    let file = list::write(&std::env::temp_dir().join("zipit-selected"), &paths)?;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(program()?);
    command.arg(entry.option).arg("--list").arg(&file).creation_flags(CREATE_NO_WINDOW);
    if let Err(e) = command.spawn() {
        let _ = std::fs::remove_file(file);
        return Err(e.into());
    }
    Ok(())
}

/// "zipit", which opens the list of entries.
#[implement(IExplorerCommand)]
pub struct Menu;

impl IExplorerCommand_Impl for Menu_Impl {
    fn GetTitle(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| text("zipit"))
    }
    fn GetIcon(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| text(&format!("{},0", program()?.display())))
    }
    fn GetToolTip(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(crate::MENU)
    }
    fn GetState(&self, items: Ref<IShellItemArray>, _: BOOL) -> Result<u32> {
        guard(|| {
            let any = selected(&items, LOOKED_AT).is_some_and(|items| !items.is_empty());
            Ok(if any { ECS_ENABLED.0 } else { ECS_HIDDEN.0 } as u32)
        })
    }
    fn Invoke(&self, _: Ref<IShellItemArray>, _: Ref<IBindCtx>) -> Result<()> {
        Ok(())
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        guard(|| Ok(List { next: Cell::new(0) }.into()))
    }
}

/// One entry of the list. It hides itself if it doesn't fit.
#[implement(IExplorerCommand)]
struct One(&'static Entry);

impl IExplorerCommand_Impl for One_Impl {
    fn GetTitle(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        guard(|| text(self.0.label))
    }
    fn GetIcon(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetToolTip(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(GUID::zeroed())
    }
    fn GetState(&self, items: Ref<IShellItemArray>, _: BOOL) -> Result<u32> {
        guard(|| {
            let items = selected(&items, LOOKED_AT).unwrap_or_default();
            let fits = entries(&items).contains(&self.0);
            Ok(if fits { ECS_ENABLED.0 } else { ECS_HIDDEN.0 } as u32)
        })
    }
    fn Invoke(&self, items: Ref<IShellItemArray>, _: Ref<IBindCtx>) -> Result<()> {
        guard(|| run(self.0, selected(&items, u32::MAX).ok_or(E_FAIL)?))
    }
    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }
    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumExplorerCommand)]
struct List {
    next: Cell<usize>,
}

impl IEnumExplorerCommand_Impl for List_Impl {
    fn Next(&self, wanted: u32, out: *mut Option<IExplorerCommand>, got: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut count = 0;
        while count < wanted
            && let Some(entry) = ENTRIES.get(self.next.get())
        {
            // SAFETY: the caller has room for `wanted` of them, and nothing there needs to be
            // dropped.
            unsafe { out.add(count as usize).write(Some(One(entry).into())) };
            self.next.set(self.next.get() + 1);
            count += 1;
        }
        if !got.is_null() {
            // SAFETY: it isn't null, so it points to a number of the caller.
            unsafe { got.write(count) };
        }
        if count == wanted { S_OK } else { S_FALSE }
    }
    fn Skip(&self, count: u32) -> Result<()> {
        self.next.set(self.next.get().saturating_add(count as usize));
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.next.set(0);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(List { next: self.next.clone() }.into())
    }
}

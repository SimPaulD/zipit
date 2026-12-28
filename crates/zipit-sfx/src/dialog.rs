//! The dialog, whose drawing is in `dialog.rc`. Everything that needs Windows directly.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows_sys::Win32::System::Ole::OleInitialize;
use windows_sys::Win32::UI::Controls::{
    ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    PBM_SETPOS, PBM_SETRANGE32, ShowScrollBar,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
    SHGetPathFromIDListW, ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DialogBoxParamW, EndDialog, GetDlgItem, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    ICON_BIG, ICON_SMALL, LoadIconW, MapDialogRect, SB_VERT, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendDlgItemMessageW,
    SendMessageW, SetDlgItemTextW, SetTimer, SetWindowPos, ShowWindow, WM_CLOSE, WM_COMMAND,
    WM_INITDIALOG, WM_NEXTDLGCTL, WM_SETICON, WM_TIMER,
};

use crate::App;

/// The controls, with their numbers in `dialog.rc`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Id {
    Extract = 1,
    Cancel = 2,
    About = 101,
    Folder = 102,
    Browse = 103,
    PasswordLabel = 104,
    Password = 105,
    Progress = 106,
    Status = 107,
    Replace = 108,
    Licences = 109,
}

const BUTTONS: [Id; 5] = [Id::Extract, Id::Cancel, Id::Browse, Id::Replace, Id::Licences];
const DIALOG: usize = 100;
const TIMER: usize = 1;

thread_local! {
    // There is only one dialog. Windows calls back while it is handled, for example when a
    // text changes, and those calls are ignored.
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Otherwise a file with the right name beside this program could be loaded.
pub fn use_only_libraries_of_windows() {
    // SAFETY: it only takes a number.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

/// Shows the dialog until it is closed.
pub fn run(app: App) {
    APP.set(Some(app));
    let controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
    };
    // SAFETY: `controls` is complete, the number stands for the dialog in this program, and
    // `handle` has the type that Windows wants.
    unsafe {
        InitCommonControlsEx(&controls);
        // For choosing a folder. If this fails, a folder can still be typed.
        OleInitialize(null());
        DialogBoxParamW(GetModuleHandleW(null()), DIALOG as _, null_mut(), Some(handle), 0);
    }
}

unsafe extern "system" fn handle(window: HWND, message: u32, w: WPARAM, _: LPARAM) -> isize {
    let dialog = Dialog(window);
    // Choosing a folder shows another window, which passes on the timer's messages.
    let with_app = |action: &mut dyn FnMut(&mut App) -> bool| {
        APP.with(|app| match app.try_borrow_mut() {
            Ok(mut app) => app.as_mut().is_some_and(action),
            Err(_) => false,
        })
    };
    let close = match message {
        WM_INITDIALOG => {
            dialog.prepare();
            with_app(&mut |app| {
                app.begin(&dialog);
                false
            });
            dialog.appear();
            return 0; // The focus is set already.
        }
        WM_TIMER => with_app(&mut |app| {
            app.tick(&dialog);
            false
        }),
        WM_COMMAND => {
            // The upper half tells what happened. For a button, 0 is a click.
            match BUTTONS.into_iter().find(|id| w == *id as usize) {
                Some(id) => with_app(&mut |app| app.pressed(&dialog, id)),
                None => return 0,
            }
        }
        WM_CLOSE => with_app(&mut |app| app.pressed(&dialog, Id::Cancel)),
        _ => return 0,
    };
    if close {
        // SAFETY: Windows gave us this window.
        unsafe { EndDialog(window, 0) };
    }
    1
}

pub struct Dialog(HWND);

// SAFETY, for all of these: the window exists as long as Windows calls `handle`, texts end
// with a zero, and buffers have the lengths given.
impl Dialog {
    fn prepare(&self) {
        unsafe {
            // The number that the build gives the icon.
            let icon = LoadIconW(GetModuleHandleW(null()), 32512 as _);
            for size in [ICON_BIG, ICON_SMALL] {
                SendMessageW(self.0, WM_SETICON, size as usize, icon as isize);
            }
            SendDlgItemMessageW(self.0, Id::Progress as i32, PBM_SETRANGE32, 0, 1000);
            SetTimer(self.0, TIMER, 100, None);
        }
    }

    fn appear(&self) {
        // Tests must not cover the user's screen.
        let is_test = cfg!(debug_assertions) && std::env::var_os("ZIPIT_SFX_TEST").is_some();
        unsafe {
            if is_test {
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(self.0, null_mut(), -4000, 0, 0, 0, flags);
            }
            ShowWindow(self.0, if is_test { SW_SHOWNOACTIVATE } else { SW_SHOW });
        }
    }

    fn item(&self, id: Id) -> HWND {
        unsafe { GetDlgItem(self.0, id as i32) }
    }

    pub fn text(&self, id: Id) -> String {
        let item = self.item(id);
        let mut text = vec![0; unsafe { GetWindowTextLengthW(item) } as usize + 1];
        let len = unsafe { GetWindowTextW(item, text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(text.get(..len as usize).unwrap_or_default())
    }

    pub fn set_text(&self, id: Id, text: &str) {
        let text = wide(OsStr::new(&text.replace('\n', "\r\n")));
        unsafe { SetDlgItemTextW(self.0, id as i32, text.as_ptr()) };
    }

    /// Only when it is needed, because most messages are short.
    pub fn show_scroll_bar(&self, id: Id, shown: bool) {
        unsafe { ShowScrollBar(self.item(id), SB_VERT, shown.into()) };
    }

    pub fn show(&self, id: Id, shown: bool) {
        unsafe { ShowWindow(self.item(id), if shown { SW_SHOW } else { SW_HIDE }) };
    }

    pub fn enable(&self, id: Id, enabled: bool) {
        unsafe { EnableWindow(self.item(id), enabled.into()) };
    }

    pub fn focus(&self, id: Id) {
        // Also selects the text and marks the button that Enter presses.
        unsafe { SendMessageW(self.0, WM_NEXTDLGCTL, self.item(id) as usize, 1) };
    }

    pub fn set_progress(&self, thousandths: u32) {
        let at = thousandths as usize;
        unsafe { SendDlgItemMessageW(self.0, Id::Progress as i32, PBM_SETPOS, at, 0) };
    }

    /// Takes the field away and closes the gap.
    pub fn remove_password(&self) {
        const ROW: i32 = 31;
        for id in [Id::PasswordLabel, Id::Password] {
            self.show(id, false);
        }
        let mut row = RECT { left: 0, top: 0, right: 0, bottom: ROW };
        let mut around = RECT::default();
        unsafe {
            MapDialogRect(self.0, &mut row);
            GetWindowRect(self.0, &mut around);
            for id in [Id::Progress, Id::Status, Id::Licences, Id::Replace, Id::Extract, Id::Cancel]
            {
                let mut at = RECT::default();
                GetWindowRect(self.item(id), &mut at);
                // Both corners, because it may be mirrored.
                let corners = (&raw mut at).cast();
                windows_sys::Win32::Graphics::Gdi::MapWindowPoints(null_mut(), self.0, corners, 2);
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                let (x, y) = (at.left, at.top - row.bottom);
                SetWindowPos(self.item(id), null_mut(), x, y, 0, 0, flags);
            }
            let (width, height) = (around.right - around.left, around.bottom - around.top);
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(self.0, null_mut(), 0, 0, width, height - row.bottom, flags);
        }
    }

    pub fn choose_folder(&self) -> Option<PathBuf> {
        let title = wide(OsStr::new("Extract to"));
        let mut name = [0u16; 260];
        let question = BROWSEINFOW {
            hwndOwner: self.0,
            pszDisplayName: name.as_mut_ptr(),
            lpszTitle: title.as_ptr(),
            ulFlags: BIF_NEWDIALOGSTYLE | BIF_RETURNONLYFSDIRS,
            ..Default::default()
        };
        let mut path = [0u16; 260];
        unsafe {
            let chosen = SHBrowseForFolderW(&question);
            if chosen.is_null() {
                return None;
            }
            let found = SHGetPathFromIDListW(chosen, path.as_mut_ptr()) != 0;
            CoTaskMemFree(chosen.cast());
            if !found {
                return None;
            }
        }
        let len = path.iter().position(|&unit| unit == 0)?;
        Some(OsString::from_wide(&path[..len]).into())
    }

    /// Shows the folder in Explorer.
    pub fn open(&self, folder: &Path) {
        let (open, folder) = (wide(OsStr::new("open")), wide(folder.as_os_str()));
        unsafe {
            ShellExecuteW(self.0, open.as_ptr(), folder.as_ptr(), null(), null(), SW_SHOWNORMAL)
        };
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

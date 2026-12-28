//! Uses the menu like Explorer does, with real files.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, ptr, thread};

use windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, IClassFactory,
};
use windows::Win32::UI::Shell::{
    ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, IExplorerCommand, ILCreateFromPathW, ILFree,
    IShellItemArray, SHCreateShellItemArrayFromIDLists,
};
use windows_core::{GUID, HSTRING, Interface, PWSTR};
use zipit_shell::{DllGetClassObject, MENU, list};

fn menu() -> IExplorerCommand {
    let mut factory = ptr::null_mut();
    unsafe {
        DllGetClassObject(&MENU, &IClassFactory::IID, &mut factory).unwrap();
        IClassFactory::from_raw(factory).CreateInstance(None).unwrap()
    }
}

fn select(paths: &[PathBuf]) -> IShellItemArray {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let ids: Vec<_> =
            paths.iter().map(|path| ILCreateFromPathW(&HSTRING::from(path.as_path()))).collect();
        assert!(ids.iter().all(|id| !id.is_null()));
        let constant: Vec<_> = ids.iter().map(|id| id.cast_const()).collect();
        let array = SHCreateShellItemArrayFromIDLists(&constant).unwrap();
        ids.iter().for_each(|id| ILFree(Some(*id)));
        array
    }
}

fn text(name: PWSTR) -> String {
    unsafe {
        let text = name.to_string().unwrap();
        CoTaskMemFree(Some(name.0.cast()));
        text
    }
}

/// The entries that Explorer would show.
fn shown(menu: &IExplorerCommand, files: &IShellItemArray) -> Vec<(String, IExplorerCommand)> {
    let mut all = Vec::new();
    unsafe {
        let list = menu.EnumSubCommands().unwrap();
        loop {
            let (mut one, mut got) = ([None], 0);
            let _ = list.Next(&mut one, Some(&mut got));
            let Some(one) = one[0].take() else { break };
            assert_eq!(got, 1);
            if one.GetState(files, false).unwrap() == ECS_ENABLED.0 as u32 {
                all.push((text(one.GetTitle(files).unwrap()), one));
            }
        }
    }
    all
}

fn names(files: &[PathBuf]) -> Vec<String> {
    {
        let files = select(files);
        shown(&menu(), &files)
    }
    .into_iter()
    .map(|(name, _)| name)
    .collect()
}

fn file(folder: &Path, name: &str) -> PathBuf {
    let path = folder.join(name);
    fs::write(&path, "x").unwrap();
    path
}

#[test]
fn explorer_sees_the_entries_that_fit() {
    let dir = tempfile::tempdir().unwrap();
    let (zip, txt) = (file(dir.path(), "a b.ZIP"), file(dir.path(), "ț 日本.txt"));
    let folder = dir.path().join("folder.zip");
    fs::create_dir(&folder).unwrap();
    let archive = [
        "Extract here",
        "Extract to folder",
        "Test",
        "Pack with zipit",
        "Pack as .zip",
        "Checksum",
    ];
    assert_eq!(names(std::slice::from_ref(&zip)), archive);
    assert_eq!(names(&[zip.clone(), txt]), archive[3..]);
    assert_eq!(names(std::slice::from_ref(&folder)), archive[3..5]);
    assert_eq!(names(&[zip.clone(), folder]), archive[3..5]);
    let (files, menu) = (select(&[zip]), menu());
    unsafe {
        assert_eq!(text(menu.GetTitle(&files).unwrap()), "zipit");
        assert_eq!(menu.GetFlags().unwrap(), ECF_HASSUBCOMMANDS.0 as u32);
        assert_eq!(menu.GetState(&files, false).unwrap(), ECS_ENABLED.0 as u32);
        assert!(text(menu.GetIcon(&files).unwrap()).ends_with(",0"));
        // Nothing at all is selected.
        assert_eq!(menu.GetState(None, false).unwrap(), ECS_HIDDEN.0 as u32);
    }
}

/// "This PC" has no path.
#[test]
fn things_without_a_path_have_no_entries() {
    let pc = select(&["::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into()]);
    let menu = menu();
    assert_eq!(unsafe { menu.GetState(&pc, false).unwrap() }, ECS_HIDDEN.0 as u32);
    assert!(shown(&menu, &pc).is_empty());
}

#[test]
fn there_is_only_one_class() {
    let mut out = ptr::null_mut();
    let code = unsafe { DllGetClassObject(&GUID::zeroed(), &IClassFactory::IID, &mut out) };
    assert_eq!(code, CLASS_E_CLASSNOTAVAILABLE);
    assert!(out.is_null());
}

/// Alone in this file to change the environment, together with nothing that reads it.
#[test]
fn an_entry_starts_the_app_once_with_all_files() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<_> =
        (0..500).map(|n| file(dir.path(), &format!("{n:03} ț {}.txt", "x".repeat(120)))).collect();
    // Instead of the app: notes what it was started with.
    let (program, out) = (dir.path().join("app.cmd"), dir.path().join("out"));
    fs::create_dir(&out).unwrap();
    let script = "@echo off\r\ncopy %3 \"%~dp0out\\%1%2\" >nul\r\necho done>\"%~dp0done\"\r\n";
    fs::write(&program, script).unwrap();
    // SAFETY: the other tests here only read this variable after it was set or not at all,
    // and for them its value doesn't matter.
    unsafe { std::env::set_var("ZIPIT_SHELL_PROGRAM", &program) };
    let array = select(&files);
    let entries = shown(&menu(), &array);
    assert_eq!(entries[0].0, "Pack with zipit");
    unsafe { entries[0].1.Invoke(&array, None).unwrap() };
    let start = Instant::now();
    while !dir.path().join("done").exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "it wasn't started");
        thread::sleep(Duration::from_millis(20));
    }
    let made: Vec<_> = fs::read_dir(&out).unwrap().map(|file| file.unwrap().path()).collect();
    assert_eq!(made, [out.join("--pack--list")]);
    // Windows may say "Program Files" where the test said "PROGRA~1".
    let real = |files: Vec<PathBuf>| -> Vec<_> {
        files.iter().map(|file| fs::canonicalize(file).unwrap()).collect()
    };
    assert_eq!(real(list::take(&made[0]).unwrap()), real(files));
}

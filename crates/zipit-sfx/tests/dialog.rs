//! Uses the real dialog like a person would, but outside of the screen.

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetDlgItem, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, SendMessageW, WM_COMMAND, WM_GETICON, WM_GETTEXT, WM_GETTEXTLENGTH, WM_SETTEXT,
};
use zipit_core::{Archive, Mode, PackOptions, Password, pack};
use zipit_testkit::compare_trees;

const EXTRACT: i32 = 1;
const CANCEL: i32 = 2;
const ABOUT: i32 = 101;
const FOLDER: i32 = 102;
const PASSWORD: i32 = 105;
const STATUS: i32 = 107;
const REPLACE: i32 = 108;
const LICENCES: i32 = 109;

struct Dialog {
    process: Child,
    window: HWND,
}

fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "waited too long: {what}");
        sleep(Duration::from_millis(20));
    }
}

/// The dialog of this process, once it is shown.
fn window_of(process: u32) -> Option<HWND> {
    struct Search(u32, HWND);
    unsafe extern "system" fn look(window: HWND, search: LPARAM) -> i32 {
        let search = unsafe { &mut *(search as *mut Search) };
        let (mut process, mut class) = (0, [0; 16]);
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), 16) };
        let is_dialog = String::from_utf16_lossy(&class[..len as usize]) == "#32770";
        if process == search.0 && is_dialog && unsafe { IsWindowVisible(window) } != 0 {
            search.1 = window;
        }
        1
    }
    let mut search = Search(process, null_mut());
    unsafe { EnumWindows(Some(look), &raw mut search as LPARAM) };
    (!search.1.is_null()).then_some(search.1)
}

impl Dialog {
    fn open(program: &Path) -> Self {
        const NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new(program);
        // Another folder than the one it is in.
        let command = command.env("ZIPIT_SFX_TEST", "1").current_dir(r"C:\");
        let process = command.creation_flags(NO_WINDOW).spawn().unwrap();
        let window = until("the dialog", || window_of(process.id()));
        Self { process, window }
    }

    fn item(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(self.window, id) }
    }

    fn text(&self, id: i32) -> String {
        let item = self.item(id);
        let mut text =
            vec![0u16; unsafe { SendMessageW(item, WM_GETTEXTLENGTH, 0, 0) } as usize + 1];
        let len =
            unsafe { SendMessageW(item, WM_GETTEXT, text.len(), text.as_mut_ptr() as LPARAM) };
        String::from_utf16_lossy(&text[..len as usize])
    }

    fn write(&self, id: i32, text: &str) {
        assert!(self.is_enabled(id));
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        unsafe { SendMessageW(self.item(id), WM_SETTEXT, 0, text.as_ptr() as LPARAM) };
    }

    fn press(&self, id: i32) {
        assert!(self.is_enabled(id) && self.is_visible(id));
        unsafe { PostMessageW(self.window, WM_COMMAND, id as usize, 0) };
    }

    fn is_visible(&self, id: i32) -> bool {
        unsafe { IsWindowVisible(self.item(id)) != 0 }
    }

    fn is_enabled(&self, id: i32) -> bool {
        unsafe { IsWindowEnabled(self.item(id)) != 0 }
    }

    /// Waits for a status that contains this.
    fn says(&self, text: &str) -> String {
        until(text, || Some(self.text(STATUS)).filter(|status| status.contains(text)))
    }

    fn close(mut self) {
        self.press(CANCEL);
        until("the program to end", || self.process.try_wait().unwrap());
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        // It may have ended already.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("my ä folder")).unwrap();
        let files = Self { dir };
        for (name, text) in [("a.txt", "hello"), ("sub/ü.txt", "more"), ("sub/b", "b")] {
            let path = files.path("src").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        files
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("my ä folder").join(name)
    }

    fn program(&self, options: impl Fn(PackOptions) -> PackOptions) -> PathBuf {
        let exe = Some(env!("CARGO_BIN_EXE_zipit-sfx").into());
        let options = options(PackOptions { exe, ..PackOptions::new(Mode::Fast) });
        let report = pack(&[self.path("src")], &self.path("My Game.exe"), &options, &()).unwrap();
        report.path
    }
}

#[test]
fn it_extracts_beside_itself() {
    let files = Files::new();
    let dialog = Dialog::open(&files.program(|options| options));
    assert_eq!(dialog.text(ABOUT), "My Game: 3 files, 10 B");
    assert_eq!(Path::new(&dialog.text(FOLDER)), files.path("My Game"));
    assert!(!dialog.is_visible(PASSWORD) && !dialog.is_visible(REPLACE));
    assert_ne!(unsafe { SendMessageW(dialog.window, WM_GETICON, 0, 0) }, 0, "the icon");
    dialog.press(EXTRACT);
    dialog.says("Extracted 3 files.");
    assert_eq!(compare_trees(&files.path("src"), &files.path("My Game")), Ok(()));
    assert_eq!(dialog.text(EXTRACT), "&Open folder");
    assert_eq!(dialog.text(CANCEL), "Close");
    dialog.close();
}

#[test]
fn it_asks_for_the_password_and_uses_the_chosen_folder() {
    let files = Files::new();
    let password = || Password::new("pä55 🔑".to_owned());
    let program = files.program(|options| PackOptions { password: Some(password()), ..options });
    let dialog = Dialog::open(&program);
    assert!(dialog.is_visible(PASSWORD));
    // Even how many files there are is secret.
    assert_eq!(dialog.text(ABOUT), "My Game");
    dialog.press(EXTRACT);
    dialog.says("Enter the password first.");
    dialog.write(PASSWORD, "wrong");
    dialog.press(EXTRACT);
    dialog.says("That password is wrong.");
    assert!(!files.path("My Game").exists());
    dialog.write(PASSWORD, "pä55 🔑");
    dialog.write(FOLDER, " ");
    dialog.press(EXTRACT);
    dialog.says("Choose a folder first.");
    dialog.write(FOLDER, &files.path("chosen/here").display().to_string());
    dialog.press(EXTRACT);
    dialog.says("Extracted 3 files.");
    assert_eq!(dialog.text(ABOUT), "My Game: 3 files, 10 B");
    assert_eq!(compare_trees(&files.path("src"), &files.path("chosen/here")), Ok(()));
    dialog.close();
}

#[test]
fn it_never_replaces_silently() {
    let files = Files::new();
    let program = files.program(|options| options);
    fs::create_dir(files.path("My Game")).unwrap();
    let mine = files.path("My Game/a.txt");
    fs::write(&mine, "mine").unwrap();
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    let status = dialog.says("1 file already exists:");
    assert!(status.ends_with("a.txt"), "{status}");
    assert_eq!(dialog.text(EXTRACT), "&Keep mine");
    // Cancel only takes the question back.
    dialog.press(CANCEL);
    until("the question to go", || (dialog.text(EXTRACT) == "&Extract").then_some(()));
    assert!(!files.path("My Game/sub").exists());
    dialog.press(EXTRACT);
    dialog.says("already exists");
    dialog.press(EXTRACT);
    dialog.says("Extracted 2 files, and kept 1 existing file.");
    assert_eq!(fs::read(&mine).unwrap(), b"mine");
    dialog.close();
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    dialog.says("3 files already exist");
    dialog.press(REPLACE);
    dialog.says("Extracted 3 files.");
    assert_eq!(fs::read(&mine).unwrap(), b"hello");
    dialog.close();
}

/// The libraries inside ask for that, and nothing else comes along with the archive.
#[test]
fn it_shows_its_licences() {
    let files = Files::new();
    let program = files.program(|options| options);
    fs::create_dir(files.path("My Game")).unwrap();
    fs::write(files.path("My Game/a.txt"), "mine").unwrap();
    let dialog = Dialog::open(&program);
    dialog.press(LICENCES);
    let text = dialog.says("MIT License");
    assert!(text.contains("Copyright (c) 2026 the zipit authors"), "{text}");
    dialog.press(LICENCES);
    until("the text to go", || dialog.text(STATUS).is_empty().then_some(()));
    // A question isn't lost.
    dialog.press(EXTRACT);
    let question = dialog.says("already exists");
    dialog.press(LICENCES);
    dialog.says("MIT License");
    dialog.press(LICENCES);
    assert_eq!(dialog.says("already exists"), question);
    dialog.press(LICENCES);
    dialog.says("MIT License");
    dialog.press(REPLACE);
    dialog.says("Extracted 3 files.");
    dialog.press(LICENCES);
    dialog.says("MIT License");
    dialog.close();
}

#[test]
fn it_says_what_could_not_be_extracted() {
    let files = Files::new();
    let program = files.program(|options| options);
    fs::create_dir(files.path("My Game")).unwrap();
    let in_use = files.path("My Game/a.txt");
    let _hold = File::options().write(true).create_new(true).share_mode(0).open(&in_use).unwrap();
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    dialog.says("already exists");
    dialog.press(REPLACE);
    let status = dialog.says("1 item was left out:");
    assert!(status.starts_with("Extracted 2 files.") && status.contains("a.txt: "), "{status}");
    assert!(!status.contains("os error"), "{status}");
    dialog.close();
}

#[test]
fn a_cut_one_is_called_damaged() {
    let files = Files::new();
    let program = files.program(|options| options);
    let whole = fs::read(&program).unwrap();
    fs::write(&program, &whole[..whole.len() - 1]).unwrap();
    let dialog = Dialog::open(&program);
    dialog.says("The archive is damaged");
    assert!(!dialog.is_enabled(EXTRACT));
    dialog.close();
}

#[test]
fn an_archive_beside_it_is_found_or_missed() {
    let files = Files::new();
    let program = files.program(|options| PackOptions { split: Some(150), ..options });
    assert!(files.path("My Game.zipit.002").exists());
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    dialog.says("Extracted 3 files.");
    assert_eq!(compare_trees(&files.path("src"), &files.path("My Game")), Ok(()));
    dialog.close();
    fs::remove_file(files.path("My Game.zipit.002")).unwrap();
    let dialog = Dialog::open(&program);
    dialog.says("My Game.zipit.002 is missing");
    dialog.close();
    fs::remove_file(files.path("My Game.zipit.001")).unwrap();
    let dialog = Dialog::open(&program);
    dialog.says("My Game.zipit is missing. It has to be in the same folder as My Game.exe.");
    dialog.close();
}

/// It is often started among other downloads, and one of them could be made to be loaded.
#[test]
fn it_loads_no_libraries_beside_it() {
    let files = Files::new();
    let program = files.program(|options| options);
    let library = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/version.dll");
    let planted = [
        "bcryptprimitives",
        "comctl32",
        "cryptbase",
        "dwmapi",
        "edputil",
        "profapi",
        "propsys",
        "textinputframework",
        "textshaping",
        "uxtheme",
        "version",
        "windows.storage",
        "wintypes",
    ];
    let planted = planted.map(|name| files.path(&format!("{name}.dll")));
    for path in &planted {
        fs::copy(&library, path).unwrap();
    }
    // Otherwise Windows would show the problem on the screen.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    dialog.says("Extracted 3 files.");
    for path in planted {
        fs::remove_file(&path).unwrap_or_else(|e| panic!("{} is loaded: {e}", path.display()));
    }
    dialog.close();
}

#[test]
fn it_can_be_stopped() {
    let files = Files::new();
    // Creating them takes a moment.
    for i in 0..4000 {
        fs::write(files.path(&format!("src/{i}")), "small").unwrap();
    }
    let program = files.program(|options| options);
    assert!(Archive::open(&program).is_ok());
    let dialog = Dialog::open(&program);
    dialog.press(EXTRACT);
    until("the work to begin", || (!dialog.is_enabled(EXTRACT)).then_some(()));
    dialog.press(CANCEL);
    dialog.says("Stopped. What was unfinished is deleted.");
    assert!(!files.path("My Game").exists());
    dialog.press(EXTRACT);
    dialog.says("Extracted 4,003 files.");
    dialog.close();
}

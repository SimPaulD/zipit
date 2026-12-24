//! Every direct Windows API call in the engine lives here.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::SystemServices::RtlUpcaseUnicodeChar;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Globalization::{
    CP_ACP, CP_OEMCP, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
    GetDiskFreeSpaceExW, MoveFileExW, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Console::{ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
    TzSpecificLocalTimeToSystemTimeEx,
};

use crate::other::NO_DATE;

/// In steps of 100 ns.
const FROM_1601_TO_1970: i64 = 116_444_736_000_000_000;

pub const READONLY: u32 = 0x1;
pub const HIDDEN: u32 = 0x2;

/// The capital letter that Windows compares names by. Differs from Unicode for a few
/// hundred letters.
pub fn upcase(letter: u16) -> u16 {
    // SAFETY: a plain table lookup.
    unsafe { RtlUpcaseUnicodeChar(letter) }
}

/// Reads text in the encoding this PC used before Unicode, as Explorer does for the names
/// in old archives.
pub fn from_oem(text: &[u8]) -> String {
    let Ok(len) = i32::try_from(text.len()) else { return String::new() };
    // No encoding makes more units than it has bytes.
    let mut wide = vec![0u16; text.len()];
    // SAFETY: both buffers are valid for the lengths given, and don't overlap.
    let written =
        unsafe { MultiByteToWideChar(CP_OEMCP, 0, text.as_ptr(), len, wide.as_mut_ptr(), len) };
    String::from_utf16_lossy(&wide[..usize::try_from(written).unwrap_or(0)])
}

/// Text in the encodings that Windows programs used before Unicode: the one of the command
/// line, and the one of windows. Leaves out those that lack a character of it.
pub fn to_old_encodings(text: &str) -> Vec<Vec<u8>> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let encoded = |code_page| {
        let len = i32::try_from(wide.len()).ok()?;
        // No encoding needs more than 4 bytes for a unit.
        let mut bytes = vec![0u8; wide.len().checked_mul(4)?];
        let room = i32::try_from(bytes.len()).ok()?;
        let mut lossy = 0;
        // SAFETY: both buffers are valid for the lengths given, and don't overlap.
        let written = unsafe {
            WideCharToMultiByte(
                code_page,
                WC_NO_BEST_FIT_CHARS,
                wide.as_ptr(),
                len,
                bytes.as_mut_ptr(),
                room,
                std::ptr::null(),
                &mut lossy,
            )
        };
        bytes.truncate(usize::try_from(written).ok()?);
        (lossy == 0 && written > 0).then_some(bytes)
    };
    [CP_OEMCP, CP_ACP].into_iter().filter_map(encoded).collect()
}

/// Year, month and day.
pub type Day = (u16, u8, u8);
/// Hour, minute and second.
pub type Time = (u8, u8, u8);

/// What a clock on this PC showed, as nanoseconds since 1970 in UTC. Knows when summer time
/// began and ended in that year.
pub fn local_to_utc_ns(date: Day, time: Time) -> Option<i64> {
    let local = SYSTEMTIME {
        wYear: date.0,
        wMonth: date.1.into(),
        wDay: date.2.into(),
        wHour: time.0.into(),
        wMinute: time.1.into(),
        wSecond: time.2.into(),
        ..Default::default()
    };
    let (mut utc, mut file_time) = (SYSTEMTIME::default(), FILETIME::default());
    // SAFETY: valid structures; no time zone means the PC's own.
    let converted = unsafe {
        TzSpecificLocalTimeToSystemTimeEx(std::ptr::null(), &local, &mut utc) != 0
            && SystemTimeToFileTime(&utc, &mut file_time) != 0
    };
    let ticks = u64::from(file_time.dwHighDateTime) << 32 | u64::from(file_time.dwLowDateTime);
    converted.then(|| file_time_to_ns(ticks))?
}

/// From Windows' own unit, 100 nanoseconds since 1601.
pub fn file_time_to_ns(ticks: u64) -> Option<i64> {
    i64::try_from(ticks).ok()?.checked_sub(FROM_1601_TO_1970)?.checked_mul(100)
}

/// What a clock on this PC showed, from nanoseconds since 1970 in UTC.
pub fn utc_ns_to_local(ns: i64) -> Option<(Day, Time)> {
    let ticks = ns_to_file_time(ns)?;
    let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: valid structures; no time zone means the PC's own.
    let converted = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) != 0
    };
    let SYSTEMTIME { wYear, wMonth, wDay, wHour, wMinute, wSecond, .. } = local;
    // Each of them is below 100.
    let small = |number: u16| number as u8;
    let date = (wYear, small(wMonth), small(wDay));
    converted.then_some((date, (small(wHour), small(wMinute), small(wSecond))))
}

/// Into Windows' own unit, 100 nanoseconds since 1601.
pub fn ns_to_file_time(ns: i64) -> Option<u64> {
    ns.div_euclid(100).checked_add(FROM_1601_TO_1970)?.try_into().ok()
}

/// Reads a line from standard input. If a person types it, it isn't shown.
pub fn read_hidden_line() -> io::Result<String> {
    struct Echo(io::Stdin, u32);
    impl Drop for Echo {
        fn drop(&mut self) {
            // SAFETY: the handle belongs to `self.0`.
            unsafe { SetConsoleMode(self.0.as_raw_handle(), self.1) };
        }
    }
    let input = io::stdin();
    let mut mode = 0;
    // SAFETY: the handle belongs to `input`, and `mode` may be written to. Fails if this
    // isn't a console, which is fine.
    let is_console = unsafe { GetConsoleMode(input.as_raw_handle(), &mut mode) } != 0;
    let _echo = is_console.then(|| Echo(io::stdin(), mode));
    // SAFETY: as above.
    if is_console
        && unsafe { SetConsoleMode(input.as_raw_handle(), mode & !ENABLE_ECHO_INPUT) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut line = Vec::new();
    input.lock().read_until(b'\n', &mut line)?;
    let end = line.iter().rposition(|byte| !matches!(byte, b'\r' | b'\n')).map_or(0, |at| at + 1);
    line.truncate(end);
    // Older programs write to a pipe like to a console.
    Ok(String::from_utf8(line).unwrap_or_else(|e| from_oem(e.as_bytes())))
}

/// Physical memory in bytes, or 4 GB if Windows won't say.
pub fn total_ram() -> u64 {
    let mut status =
        MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `status` is a valid, writable MEMORYSTATUSEX with its length set.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 { status.ullTotalPhys } else { 4 << 30 }
}

/// The PC doesn't fall asleep until this is dropped. The screen may still turn off.
pub fn keep_awake() -> KeepAwake {
    // SAFETY: only changes a setting of this thread.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    KeepAwake(PhantomData)
}

/// Belongs to one thread, so it can't be sent to another.
pub struct KeepAwake(PhantomData<*const ()>);

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Bytes this user may still write to the drive that holds `folder`.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let name = wide(&folder.join(""))?; // network folders need the final backslash
    let mut free = 0;
    // SAFETY: `name` ends with a zero and `free` is writable; both outlive the call.
    // The two other results are optional.
    succeeded(unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, null_mut(), null_mut()) })?;
    Ok(free)
}

/// Renames a file or folder, and fails if the new name is taken.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both names end with a zero and outlive the call.
    succeeded(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) })
}

/// Replaces `to`, even if it is read-only.
#[allow(clippy::permissions_set_readonly_false)] // that lint is about Unix
pub fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let old = to.symlink_metadata()?.permissions();
    if old.readonly() {
        let mut writable = old.clone();
        writable.set_readonly(false);
        fs::set_permissions(to, writable)?;
    }
    fs::rename(from, to).inspect_err(|_| {
        if old.readonly() {
            let _ = fs::set_permissions(to, old.clone());
        }
    })
}

/// Deletes a file, even if it is read-only.
#[allow(clippy::permissions_set_readonly_false)] // that lint is about Unix
pub fn remove(path: &Path) -> io::Result<()> {
    let mut permissions = path.symlink_metadata()?.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_file(path)
}

/// Tries again for a while if something, usually a virus scanner, has the file open.
pub fn patiently(limit: Duration, mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    let start = Instant::now();
    let mut pause = Duration::from_millis(5);
    loop {
        match action() {
            Err(e)
                if matches!(e.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION))
                    && start.elapsed() + pause < limit =>
            {
                thread::sleep(pause);
                pause *= 2;
            }
            result => return result,
        }
    }
}

/// Sets the modified date in nanoseconds since 1970, unless it is [`NO_DATE`], and adds
/// the flags that are true.
pub fn set_date_and_flags(
    file: &File,
    modified_ns: i64,
    readonly: bool,
    hidden: bool,
) -> io::Result<()> {
    let flags = if readonly { READONLY } else { 0 } | if hidden { HIDDEN } else { 0 };
    let info = FILE_BASIC_INFO {
        // Windows leaves everything that is 0 as it was.
        LastWriteTime: if modified_ns == NO_DATE {
            0
        } else {
            modified_ns.div_euclid(100) + FROM_1601_TO_1970
        },
        FileAttributes: if flags == 0 { 0 } else { file.metadata()?.file_attributes() | flags },
        ..Default::default()
    };
    // SAFETY: the handle is open, and `info` is what FileBasicInfo calls for, with its size.
    succeeded(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    })
}

pub fn set_folder_date_and_flags(
    folder: &Path,
    modified_ns: i64,
    readonly: bool,
    hidden: bool,
) -> io::Result<()> {
    let folder = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)?;
    set_date_and_flags(&folder, modified_ns, readonly, hidden)
}

/// The note Windows attaches to downloaded files, which triggers its safety warnings.
pub fn read_web_mark(path: &Path) -> Option<Vec<u8>> {
    let mut mark = Vec::new();
    File::open(web_mark_path(path).ok()?).ok()?.take(64 << 10).read_to_end(&mut mark).ok()?;
    Some(mark)
}

pub fn write_web_mark(path: &Path, mark: &[u8]) -> io::Result<()> {
    fs::write(web_mark_path(path)?, mark)
}

fn web_mark_path(path: &Path) -> io::Result<PathBuf> {
    // Made absolute, because `a:Zone.Identifier` would mean drive A.
    let mut name = OsString::from(std::path::absolute(path)?);
    name.push(":Zone.Identifier");
    Ok(name.into())
}

/// Zero-ended, and in the `\\?\` form, which has no 260-character limit.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    const SLASH: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    let full: Vec<u16> = std::path::absolute(path)?.as_os_str().encode_wide().collect();
    let (prefix, rest) = match &full[..] {
        [SLASH, SLASH, QUESTION | DOT, SLASH, ..] => ("", &full[..]),
        [SLASH, SLASH, rest @ ..] => (r"\\?\UNC\", rest),
        all => (r"\\?\", all),
    };
    Ok(prefix.encode_utf16().chain(rest.iter().copied()).chain([0]).collect())
}

fn succeeded(result: i32) -> io::Result<()> {
    if result != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::process::CommandExt;
    use std::time::SystemTime;

    #[test]
    fn the_pc_stays_awake_only_during_work() {
        // Setting a state returns the one before.
        // SAFETY: only changes a setting of this thread.
        let state = || unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        let awake = keep_awake();
        assert_eq!(state(), ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        drop(awake);
        drop(keep_awake());
        assert_eq!(state(), ES_CONTINUOUS);
    }

    #[test]
    fn old_text_is_read_like_explorer_does() {
        assert_eq!(from_oem(b"plain"), "plain");
        assert_eq!(from_oem(b""), "");
        // `cmd` writes text in the same encoding.
        let bat = tempfile::tempdir().unwrap();
        let file = bat.path().join("out.txt");
        let command = format!("echo ä>\"{}\"", file.display());
        let done = std::process::Command::new("cmd").arg("/c").raw_arg(command).status().unwrap();
        assert!(done.success());
        let written = fs::read(&file).unwrap();
        assert_eq!(from_oem(written.trim_ascii()), "ä");
    }

    #[test]
    fn free_space_is_known_even_for_long_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let long = dir
            .path()
            .join("a rather long folder name to go past the limit".repeat(4))
            .join("b".repeat(200));
        fs::create_dir_all(&long).unwrap();
        for folder in [dir.path(), &long] {
            let free = free_space(folder).unwrap();
            assert!(free > 1 << 20 && free < 1 << 60, "{free}");
        }
        assert!(free_space(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn dates_and_flags_are_set_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let date = SystemTime::UNIX_EPOCH - Duration::from_secs(86_400); // before 1970
        set_date_and_flags(&File::create(&path).unwrap(), -86_400_000_000_000, true, true).unwrap();
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.modified().unwrap(), date);
        assert_eq!(meta.file_attributes() & (READONLY | HIDDEN), READONLY | HIDDEN);
        zipit_testkit::clear_readonly(dir.path());
    }

    #[test]
    fn an_unknown_date_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "").unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        set_date_and_flags(&file, NO_DATE, false, true).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!(after.modified().unwrap(), before);
        assert_eq!(after.file_attributes() & HIDDEN, HIDDEN);
    }

    #[test]
    fn local_dates_follow_summer_time() {
        // Noon in UTC, once in winter and once in summer.
        for ns in [1_611_144_000_000_000_000, 1_626_782_400_000_000_000] {
            let (date, time) = utc_ns_to_local(ns).unwrap();
            assert_eq!((date.0, date.2), (2021, 20));
            assert_eq!(local_to_utc_ns(date, time), Some(ns));
            assert_eq!(file_time_to_ns(ns_to_file_time(ns).unwrap()), Some(ns));
        }
    }

    #[test]
    fn renaming_to_a_taken_name_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("c"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename_new(&a, &b).is_err());
        assert_eq!(fs::read(&b).unwrap(), b"b");
        rename_new(&a, &c).unwrap();
        assert_eq!(fs::read(&c).unwrap(), b"a");
    }
}

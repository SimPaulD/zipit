//! Every direct Windows API call in the engine lives here.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read};
use std::marker::PhantomData;
use std::ops::Range;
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
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
    GetCompressedFileSizeW, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, MoveFileExW,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::Console::{ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FILE_SET_SPARSE_BUFFER, FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA,
};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
    TzSpecificLocalTimeToSystemTimeEx,
};
use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    SHFILEOPSTRUCTW, SHFileOperationW,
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
    decode(text, CP_OEMCP)
}

/// Like [`from_oem`], with the encoding of programs that had windows.
pub fn from_ansi(text: &[u8]) -> String {
    decode(text, CP_ACP)
}

fn decode(text: &[u8], encoding: u32) -> String {
    let Ok(len) = i32::try_from(text.len()) else { return String::new() };
    // No encoding makes more units than it has bytes.
    let mut wide = vec![0u16; text.len()];
    // SAFETY: both buffers are valid for the lengths given, and don't overlap.
    let written =
        unsafe { MultiByteToWideChar(encoding, 0, text.as_ptr(), len, wide.as_mut_ptr(), len) };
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

/// Windows gives back the space of a sparse file in pieces of this size.
pub const FREE_UNIT: u64 = 64 << 10;

/// From now on, parts of the file that were never written or were freed take no space. It can
/// only be turned off for a file that has no such parts.
pub fn make_sparse(file: &File, on: bool) -> io::Result<()> {
    control(file, FSCTL_SET_SPARSE, &FILE_SET_SPARSE_BUFFER { SetSparse: on.into() })
}

/// Replaces this part of a sparse file by zeros. Whole units of [`FREE_UNIT`] give their
/// space back.
pub fn free_range(file: &File, range: Range<u64>) -> io::Result<()> {
    if range.is_empty() {
        return Ok(());
    }
    let place = |at| i64::try_from(at).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let range = FILE_ZERO_DATA_INFORMATION {
        FileOffset: place(range.start)?,
        BeyondFinalZero: place(range.end)?,
    };
    control(file, FSCTL_SET_ZERO_DATA, &range)
}

fn control<T>(file: &File, code: u32, input: &T) -> io::Result<()> {
    let mut written = 0;
    // SAFETY: the handle is open, `input` is what the code calls for, with its size, there is
    // no output, and `written` is writable.
    succeeded(unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            (&raw const *input).cast(),
            size_of::<T>() as u32,
            null_mut(),
            0,
            &mut written,
            null_mut(),
        )
    })
}

/// How much space a file takes on its drive.
pub fn disk_use(path: &Path) -> io::Result<u64> {
    let name = wide(path)?;
    let mut high = 0;
    // SAFETY: `name` ends with a zero and `high` is writable; both outlive the call.
    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
    if low == u32::MAX {
        let error = io::Error::last_os_error();
        // It may also be the size.
        if error.raw_os_error() != Some(0) {
            return Err(error);
        }
    }
    Ok(u64::from(high) << 32 | u64::from(low))
}

/// The top folder of the drive that holds `path`, with a zero at the end.
fn drive_of(path: &Path) -> io::Result<Vec<u16>> {
    let path = plain(std::path::absolute(path)?.as_os_str())?;
    let mut drive = vec![0u16; path.len() + 1];
    // SAFETY: the name ends with a zero, and the buffer has the length given.
    succeeded(unsafe {
        GetVolumePathNameW(path.as_ptr(), drive.as_mut_ptr(), drive.len() as u32)
    })?;
    Ok(drive)
}

/// Whether both are on one drive, however its letters and folders are set up.
pub fn same_drive(a: &Path, b: &Path) -> io::Result<bool> {
    let name = |path| {
        let drive = drive_of(path)?;
        let mut name = [0u16; 64];
        // SAFETY: `drive` ends with a zero, and the buffer has the length given.
        succeeded(unsafe {
            GetVolumeNameForVolumeMountPointW(drive.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        })?;
        io::Result::Ok(name)
    };
    Ok(name(a)? == name(b)?)
}

/// Whether the drive with this file or folder can free parts of files, and store the note about it.
pub fn can_free(path: &Path) -> io::Result<bool> {
    const SPARSE_FILES: u32 = 0x40;
    const NAMED_STREAMS: u32 = 0x4_0000;
    let drive = drive_of(path)?;
    let mut flags = 0;
    // SAFETY: `drive` ends with a zero and `flags` is writable. The other results are optional.
    succeeded(unsafe {
        GetVolumeInformationW(
            drive.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    })?;
    Ok(flags & SPARSE_FILES != 0 && flags & NAMED_STREAMS != 0)
}

/// How many more names (hard links) this file has.
pub fn other_names(file: &File) -> io::Result<u32> {
    Ok(about(file)?.nNumberOfLinks.saturating_sub(1))
}

fn about(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open as long as `file` is borrowed, and `info` is writable.
    succeeded(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    Ok(info)
}

/// Tells whether a file is still the same one, with the same content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    drive: u32,
    number: u64,
    size: u64,
    modified: u64,
}

impl FileId {
    pub fn of(file: &File) -> io::Result<Self> {
        let info = about(file)?;
        let join = |high, low| u64::from(high) << 32 | u64::from(low);
        let modified = info.ftLastWriteTime;
        Ok(Self {
            drive: info.dwVolumeSerialNumber,
            number: join(info.nFileIndexHigh, info.nFileIndexLow),
            size: join(info.nFileSizeHigh, info.nFileSizeLow),
            modified: join(modified.dwHighDateTime, modified.dwLowDateTime),
        })
    }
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
pub fn remove(path: &Path) -> io::Result<()> {
    make_writable(path)?;
    fs::remove_file(path)
}

#[allow(clippy::permissions_set_readonly_false)] // that lint is about Unix
pub fn make_writable(path: &Path) -> io::Result<()> {
    let mut permissions = path.symlink_metadata()?.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

/// Makes sure that the file is read from the disk next time, not from memory. Windows
/// forgets its copy when a file is opened this way and nobody else has it open.
pub fn forget_cached(path: &Path) -> io::Result<()> {
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path).map(|_| ())
}

/// How many bytes fit into the recycle bin that this path would go to. Nothing if there
/// is none, or if the user has turned it off: Windows would delete the files for good.
pub fn recycle_bin_room(path: &Path) -> Option<u64> {
    const FIXED: u32 = 3;
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
    let drive = drive_of(path).ok()?;
    let mut volume = [0u16; 64];
    // SAFETY: `drive` ends with a zero, and the buffer has the length given.
    let found = unsafe {
        GetDriveTypeW(drive.as_ptr()) == FIXED
            && GetVolumeNameForVolumeMountPointW(
                drive.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            ) != 0
    };
    if !found {
        return None;
    }
    // Looks like `\\?\Volume{…}\`.
    let volume = String::from_utf16_lossy(&volume);
    let id = &volume[volume.find('{')?..=volume.find('}')?];
    let setting = |name| current_user_number(&format!(r"{KEY}\{id}"), name);
    if setting("NukeOnDelete").is_some_and(|value| value != 0) {
        return None;
    }
    // Without a setting, it is some percent of the drive. Windows asks if it isn't enough.
    Some(setting("MaxCapacity").map_or(u64::MAX, |megabytes| u64::from(megabytes) << 20))
}

fn current_user_number(key: &str, name: &str) -> Option<u32> {
    let (key, name) = (plain(OsStr::new(key)).ok()?, plain(OsStr::new(name)).ok()?);
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: the names end with a zero, and `value` has room for the `size` bytes.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (result == 0).then_some(value)
}

/// What Windows reports if another program doesn't share a file.
pub const IN_USE: i32 = 32;

/// Fails if a program has it open in a way that prevents moving it.
pub fn can_be_moved(path: &Path) -> io::Result<()> {
    const DELETE: u32 = 0x1_0000;
    const FLAGS: u32 = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    File::options().access_mode(DELETE).custom_flags(FLAGS).open(path).map(drop)
}

/// Moves files and folders to the recycle bin. Before deleting anything for good, Windows
/// asks the user.
pub fn recycle(paths: &[PathBuf]) -> io::Result<()> {
    // This old call knows no longer names.
    const LONGEST: usize = 259;
    let mut from = Vec::new();
    for path in paths {
        let path = plain(std::path::absolute(path)?.as_os_str())?;
        if path.len() > LONGEST + 1 {
            return Err(io::Error::other("the name is too long"));
        }
        from.extend(path);
    }
    if from.is_empty() {
        return Ok(());
    }
    from.push(0);
    let flags =
        FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING;
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: flags as u16,
        ..Default::default()
    };
    // SAFETY: each name ends with a zero, the list with another one, and it outlives the call.
    let result = unsafe { SHFileOperationW(&mut operation) };
    if result != 0 {
        return Err(io::Error::other(format!("error {result}")));
    }
    if operation.fAnyOperationsAborted != 0 {
        return Err(io::Error::other("it was stopped"));
    }
    match paths.iter().find(|path| path.symlink_metadata().is_ok()) {
        Some(path) => Err(io::Error::other(format!("{} is still there", path.display()))),
        None => Ok(()),
    }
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
/// Ends with a zero. Another one in it would cut it short.
fn plain(text: &OsStr) -> io::Result<Vec<u16>> {
    let text: Vec<u16> = text.encode_wide().collect();
    if text.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(text.into_iter().chain([0]).collect())
}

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
    use std::os::windows::fs::FileExt;

    use super::*;

    /// Shows that the settings are found: this drive has a recycle bin of some size.
    #[test]
    fn the_recycle_bin_of_a_drive() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recycle_bin_room(dir.path()).is_some_and(|room| room > 0));
        assert_eq!(recycle_bin_room(Path::new(r"\\localhost\nowhere\file")), None);
    }

    #[test]
    fn names_too_long_for_the_recycle_bin_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x".repeat(250));
        fs::write(&file, "long").unwrap();
        assert!(recycle(std::slice::from_ref(&file)).is_err());
        assert!(file.exists());
    }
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
        // `cmd` writes text in the same encoding, unless its console was set to another one.
        const A_CONSOLE_OF_ITS_OWN: u32 = 0x0800_0000;
        let bat = tempfile::tempdir().unwrap();
        let file = bat.path().join("out.txt");
        let command = format!("echo ä>\"{}\"", file.display());
        let mut cmd = std::process::Command::new("cmd");
        let cmd = cmd.arg("/c").raw_arg(command).creation_flags(A_CONSOLE_OF_ITS_OWN);
        let done = cmd.status().unwrap();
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

    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;

    fn for_writing(path: &Path) -> File {
        OpenOptions::new().read(true).write(true).open(path).unwrap()
    }

    #[test]
    fn freed_ranges_give_their_space_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(can_free(dir.path()).unwrap());
        let path = dir.path().join("a.bin");
        let data = zipit_testkit::noise("free", 4 * MIB as usize);
        fs::write(&path, &data).unwrap();
        let reader = File::open(&path).unwrap();
        let file = for_writing(&path);
        assert_eq!(disk_use(&path).unwrap(), 4 * MIB);
        make_sparse(&file, true).unwrap();
        free_range(&file, 0..0).unwrap();
        assert_eq!(disk_use(&path).unwrap(), 4 * MIB);
        free_range(&file, 0..3 * MIB).unwrap();
        assert_eq!(disk_use(&path).unwrap(), MIB);
        assert_eq!(reader.metadata().unwrap().len(), 4 * MIB);
        let mut rest = vec![0; MIB as usize];
        assert_eq!(reader.seek_read(&mut rest, 3 * MIB).unwrap(), rest.len());
        assert!(rest == data[3 * MIB as usize..]);
    }

    #[test]
    fn only_whole_units_are_freed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, zipit_testkit::noise("units", MIB as usize)).unwrap();
        let file = for_writing(&path);
        make_sparse(&file, true).unwrap();
        free_range(&file, 10 * KIB..110 * KIB).unwrap();
        assert_eq!(disk_use(&path).unwrap(), MIB);
        free_range(&file, 0..200 * KIB).unwrap();
        assert_eq!(disk_use(&path).unwrap(), MIB - 3 * FREE_UNIT);
    }

    #[test]
    fn a_sparse_file_takes_only_what_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let file = File::create(&path).unwrap();
        make_sparse(&file, true).unwrap();
        file.set_len(4 << 30).unwrap();
        file.seek_write(&vec![7; MIB as usize], 3 << 30).unwrap();
        assert!(disk_use(&path).unwrap() <= MIB + FREE_UNIT);

        const SPARSE: u32 = 0x200;
        let path = dir.path().join("full.bin");
        let file = for_writing_new(&path);
        make_sparse(&file, true).unwrap();
        let data = zipit_testkit::noise("full", 8 * MIB as usize + 5);
        file.set_len(data.len() as u64).unwrap();
        file.seek_write(&data[MIB as usize..], MIB).unwrap();
        file.seek_write(&data[..MIB as usize], 0).unwrap();
        assert!(file.metadata().unwrap().file_attributes() & SPARSE != 0);
        make_sparse(&file, false).unwrap();
        assert!(file.metadata().unwrap().file_attributes() & SPARSE == 0);
        assert!(fs::read(&path).unwrap() == data);
    }

    fn for_writing_new(path: &Path) -> File {
        OpenOptions::new().read(true).write(true).create_new(true).open(path).unwrap()
    }

    #[test]
    fn other_names_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, "x").unwrap();
        assert_eq!(other_names(&File::open(&path).unwrap()).unwrap(), 0);
        fs::hard_link(&path, dir.path().join("b.bin")).unwrap();
        assert_eq!(other_names(&File::open(&path).unwrap()).unwrap(), 1);
        assert!(same_drive(&path, dir.path()).unwrap());
    }
}

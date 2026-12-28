//! Paths in a file, for more of them than a command line can hold.
//!
//! The file is UTF-16 with a zero behind each path. Zero can't be part of a name, and names
//! that aren't valid Unicode stay as they are.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::{fs, io, process};

pub fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let letters = |path: &PathBuf| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    paths.iter().flat_map(letters).flat_map(u16::to_le_bytes).collect()
}

pub fn decode(text: &[u8]) -> Vec<PathBuf> {
    let text: Vec<_> = text.as_chunks().0.iter().map(|two| u16::from_le_bytes(*two)).collect();
    let paths = text.split(|letter| *letter == 0).filter(|path| !path.is_empty());
    paths.map(|path| OsString::from_wide(path).into()).collect()
}

/// Returns the new file.
pub fn write(folder: &Path, paths: &[PathBuf]) -> io::Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    fs::create_dir_all(folder)?;
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let file = folder.join(format!("{}-{count}.list", process::id()));
    fs::write(&file, encode(paths))?;
    Ok(file)
}

/// Reads the file and deletes it.
pub fn take(file: &Path) -> io::Result<Vec<PathBuf>> {
    let paths = decode(&fs::read(file)?);
    // One that stays behind does no harm.
    let _ = fs::remove_file(file);
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lists_and_odd_names_come_back_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let long = "ț".repeat(200);
        let mut paths: Vec<PathBuf> = (0..500).map(|n| format!(r"C:\{n}\{long}").into()).collect();
        let half: Vec<u16> = r"C:\日本 ".encode_utf16().chain([0xD800]).collect();
        paths.push(OsString::from_wide(&half).into());
        let (one, two) = (write(dir.path(), &paths).unwrap(), write(dir.path(), &[]).unwrap());
        assert_ne!(one, two);
        assert_eq!(take(&one).unwrap(), paths);
        assert_eq!(take(&two).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(take(&one).is_err());
    }
}

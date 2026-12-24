//! A file, or the numbered parts of one, read as a whole.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::Kind;
use crate::program::{archive_start, find_other};
use crate::winfs::FileId;
use crate::{Error, Result};

const BUFFER: usize = 64 << 10;

/// Reads `name.7z.001`, `name.7z.002` and so on like one file. A clone reads on its own.
pub(crate) struct Parts {
    files: Arc<Files>,
    /// Which part of it this is.
    start: u64,
    len: u64,
    at: u64,
    buffer: Vec<u8>,
    buffer_at: u64,
    /// What was found behind a program.
    behind: Option<Kind>,
}

struct Files {
    /// Each part and where it starts.
    parts: Vec<(File, u64)>,
    /// How much of the program in front of the archive to leave out.
    skip: u64,
    is_program: bool,
    len: u64,
    /// The first part.
    path: PathBuf,
    /// Its name.
    name: String,
    modified: Option<SystemTime>,
    /// What the part after the last one would be called, if this is a split archive.
    next: Option<PathBuf>,
}

/// What is known about the file of an archive, apart from its content.
#[derive(Clone, Debug, Default)]
pub(crate) struct Origin {
    /// As it was when the archive was opened.
    pub id: Option<FileId>,
    pub is_split: bool,
    pub is_program: bool,
}

impl Parts {
    /// Opens a file, or all parts if it is one of several.
    pub fn open(path: &Path) -> Result<Self> {
        let mut paths = vec![path.to_path_buf()];
        let mut next = None;
        if let Some((name, digits, number)) = split_name(path) {
            let part = |n: u64| numbered(path, &name, digits, n);
            paths = (1..).map(part).take_while(|path| path.is_file()).collect();
            let missing = paths.len() as u64 + 1;
            if number > missing || has_later_part(path, &name, missing) {
                return Err(Error::MissingPart(part(missing)));
            }
            next = Some(part(missing));
        }
        let first = paths.first().cloned().unwrap_or_default();
        let name = first.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (mut parts, mut len, mut modified) = (Vec::new(), 0, None);
        let (mut skip, mut behind) = (0, None);
        for path in paths {
            let io_error = |source| Error::Io { path: path.clone(), source };
            let file = File::open(&path).map_err(io_error)?;
            let meta = file.metadata().map_err(io_error)?;
            modified = modified.or(meta.modified().ok());
            if next.is_none() {
                skip = match archive_start(&file).map_err(io_error)? {
                    Some(start) => start,
                    None => {
                        let found = find_other(&file).map_err(io_error)?;
                        behind = found.map(|(kind, _)| kind);
                        found.map_or(0, |(_, start)| start)
                    }
                };
            }
            parts.push((file, len));
            len += meta.len().saturating_sub(skip);
        }
        let is_program = skip > 0 || behind.is_some();
        let files = Files { parts, skip, is_program, len, path: first, name, modified, next };
        Ok(Self { behind, ..Self::new(files.into()) })
    }

    fn new(files: Arc<Files>) -> Self {
        let len = files.len;
        Self { files, start: 0, len, at: 0, buffer: Vec::new(), buffer_at: 0, behind: None }
    }

    /// Only the part from `at` on, as if it was a file of its own with the same name.
    pub fn section(&self, at: u64, len: u64) -> Self {
        let at = at.min(self.len);
        let mut section = Self::new(Arc::clone(&self.files));
        (section.start, section.len) = (self.start + at, len.min(self.len - at));
        section
    }

    pub fn origin(&self) -> Origin {
        let Files { parts, is_program, next, .. } = &*self.files;
        let id = parts.first().and_then(|(file, _)| FileId::of(file).ok());
        Origin { id, is_split: next.is_some(), is_program: *is_program }
    }

    /// The type of an archive with another program in front, which was found out already.
    pub fn behind(&self) -> Option<Kind> {
        self.behind
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// The file, or the first part.
    pub fn path(&self) -> &Path {
        &self.files.path
    }

    /// The archive's name, without the number of a part.
    pub fn name(&self) -> &str {
        let name = &self.files.name;
        if self.files.next.is_some() {
            name.rsplit_once('.').map_or(name, |(name, _)| name)
        } else {
            name
        }
    }

    /// The archive's name without its extension.
    pub fn stem(&self) -> String {
        let name = Path::new(self.name());
        name.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Reads a little from anywhere, without a buffer. Returns how much there was.
    pub fn read_at(&self, out: &mut [u8], at: u64) -> io::Result<usize> {
        let left = usize::try_from(self.len.saturating_sub(at)).unwrap_or(usize::MAX);
        let len = out.len().min(left);
        self.files.read_at(&mut out[..len], self.start + at).map_err(real)
    }

    pub fn modified(&self) -> Option<SystemTime> {
        self.files.modified
    }

    /// What to look for if the archive turns out to go on after the last part.
    pub fn next_part(&self) -> Option<PathBuf> {
        self.files.next.clone()
    }
}

/// `a.7z.`, 3 digits at least, and number 2 for `a.7z.002`.
fn split_name(path: &Path) -> Option<(String, usize, u64)> {
    let digits = path.extension()?.to_str()?;
    let is_number = digits.len() >= 3 && digits.bytes().all(|byte| byte.is_ascii_digit());
    let number = digits.parse().ok().filter(|&number| is_number && number > 0)?;
    let name = path.file_name()?.to_str()?;
    let before = name[..name.len() - digits.len()].to_owned();
    // `a.1000` follows `a.999`, unless there is an `a.0001`.
    let mut width = digits.len();
    if width > 3 && !digits.starts_with('0') && !numbered(path, &before, width, 1).is_file() {
        width = 3;
    }
    Some((before, width, number))
}

fn numbered(path: &Path, name: &str, digits: usize, number: u64) -> PathBuf {
    path.with_file_name(format!("{name}{number:0digits$}"))
}

/// All files that look like parts of `path`, in no particular order.
pub(crate) fn numbered_parts(path: &Path) -> Vec<PathBuf> {
    let Some(name) = path.file_name() else { return Vec::new() };
    let name = name.to_string_lossy().to_lowercase() + ".";
    let mut parts = files_beside(path);
    parts.retain(|file| split_name(file).is_some_and(|(other, ..)| other.to_lowercase() == name));
    parts
}

fn files_beside(path: &Path) -> Vec<PathBuf> {
    let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty());
    let Ok(files) = fs::read_dir(folder.unwrap_or(Path::new("."))) else { return Vec::new() };
    // With the path as it was given.
    files.filter_map(|file| Some(path.with_file_name(file.ok()?.file_name()))).collect()
}

/// Whether this is a numbered file, like `a.002`, whose first part starts like an archive.
pub fn is_part_of_archive(path: &Path) -> bool {
    split_name(path).is_some_and(|(name, digits, _)| {
        let first = numbered(path, &name, digits, 1);
        Kind::of(&first).is_ok_and(|kind| kind.is_some())
    })
}

fn has_later_part(path: &Path, name: &str, after: u64) -> bool {
    files_beside(path)
        .iter()
        .filter_map(|file| split_name(file))
        .any(|(other, _, number)| number > after && other.to_lowercase() == name.to_lowercase())
}

impl Clone for Parts {
    fn clone(&self) -> Self {
        Self { at: self.at, ..self.section(0, self.len) }
    }
}

impl Files {
    fn read_at(&self, buffer: &mut [u8], at: u64) -> io::Result<usize> {
        if at >= self.len {
            return Ok(0);
        }
        let part = self.parts.partition_point(|&(_, start)| start <= at).max(1) - 1;
        // Empty parts are passed over.
        for (file, start) in self.parts.get(part..).unwrap_or_default() {
            let n = file.seek_read(buffer, at.max(*start) - start + self.skip)?;
            if n > 0 {
                return Ok(n);
            }
        }
        Ok(0)
    }
}

/// So that a drive that was pulled out isn't mistaken for a damaged archive.
fn real(e: io::Error) -> io::Error {
    io::Error::other(Error::from(e))
}

impl Read for Parts {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let within = |parts: &Self| {
            let skip = usize::try_from(parts.at.checked_sub(parts.buffer_at)?).ok()?;
            parts.buffer.get(skip..).filter(|rest| !rest.is_empty()).map(<[u8]>::len)
        };
        if within(self).is_none() {
            if out.len() >= BUFFER {
                let n = self.read_at(out, self.at)?;
                self.at += n as u64;
                return Ok(n);
            }
            let mut buffer = std::mem::take(&mut self.buffer);
            buffer.resize(BUFFER, 0);
            let read = self.read_at(&mut buffer, self.at);
            buffer.truncate(*read.as_ref().unwrap_or(&0));
            (self.buffer, self.buffer_at) = (buffer, self.at);
            read?;
        }
        let rest = &self.buffer[self.buffer.len() - within(self).unwrap_or(0)..];
        let n = rest.len().min(out.len());
        out[..n].copy_from_slice(&rest[..n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Parts {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_at(parts: &mut Parts, at: u64, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        parts.seek(SeekFrom::Start(at)).unwrap();
        parts.read_exact(&mut data).unwrap();
        data
    }

    #[test]
    fn parts_read_like_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = zipit_testkit::noise("parts", 3 * BUFFER + 10);
        let cuts = [0, 100, BUFFER + 101, data.len()];
        for (i, cut) in cuts.windows(2).enumerate() {
            let name = format!("a.7z.{:03}", i + 1);
            fs::write(dir.path().join(name), &data[cut[0]..cut[1]]).unwrap();
        }
        // Another program's file, which doesn't belong to them.
        fs::write(dir.path().join("a.7z.txt"), "x").unwrap();
        for opened in ["a.7z.001", "a.7z.002", "A.7Z.003"] {
            let mut parts = Parts::open(&dir.path().join(opened)).unwrap();
            assert_eq!(parts.len(), data.len() as u64);
            assert_eq!(parts.name(), &opened[..4]);
            assert_eq!(parts.next_part(), Some(dir.path().join(format!("{}.004", &opened[..4]))));
            let mut all = Vec::new();
            parts.read_to_end(&mut all).unwrap();
            assert!(all == data);
            for (at, len) in [(99, 2), (0, 101), (98, BUFFER + 10), (BUFFER as u64, 200), (5, 1)] {
                let mut other = parts.clone();
                assert!(read_at(&mut other, at, len) == data[at as usize..at as usize + len]);
            }
            assert_eq!(parts.seek(SeekFrom::End(-3)).unwrap(), data.len() as u64 - 3);
            assert_eq!(parts.seek(SeekFrom::Current(1)).unwrap(), data.len() as u64 - 2);
            assert!(parts.seek(SeekFrom::Current(-(data.len() as i64))).is_err());
            parts.seek(SeekFrom::End(5)).unwrap();
            assert_eq!(parts.read(&mut [0; 9]).unwrap(), 0);
        }
    }

    #[test]
    fn a_section_reads_like_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = zipit_testkit::noise("section", 3 * BUFFER);
        let path = dir.path().join("a.deb");
        fs::write(&path, &data).unwrap();
        let whole = Parts::open(&path).unwrap();
        let mut section = whole.section(10, 2 * BUFFER as u64).section(5, BUFFER as u64);
        let want = &data[15..][..BUFFER];
        let mut all = Vec::new();
        section.read_to_end(&mut all).unwrap();
        assert!(all == want && section.len() == want.len() as u64);
        assert_eq!(section.seek(SeekFrom::End(-3)).unwrap(), want.len() as u64 - 3);
        assert_eq!(section.clone().read(&mut [0; 9]).unwrap(), 3);
        assert_eq!(section.read_at(&mut [0; 9], want.len() as u64 - 2).unwrap(), 2);
        assert_eq!(section.read_at(&mut [0; 9], want.len() as u64 + 2).unwrap(), 0);
        assert!(read_at(&mut section, 100, 50) == want[100..150]);
        assert_eq!(whole.section(3 * BUFFER as u64 + 5, 9).len(), 0);
    }

    #[test]
    fn a_missing_part_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let file = |n: u32| dir.path().join(format!("a.zip.{n:03}"));
        for n in [1, 2, 4] {
            fs::write(file(n), "x").unwrap();
        }
        for opened in [1, 2, 4] {
            let result = Parts::open(&file(opened)).err();
            assert!(
                matches!(&result, Some(Error::MissingPart(path)) if *path == file(3)),
                "{result:?}"
            );
        }
        fs::remove_file(file(1)).unwrap();
        let result = Parts::open(&file(2)).err();
        assert!(
            matches!(&result, Some(Error::MissingPart(path)) if *path == file(1)),
            "{result:?}"
        );
    }

    #[test]
    fn an_ordinary_file_is_one_part() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.zip", "b.12", "c.000", "no extension"] {
            let path = dir.path().join(name);
            fs::write(&path, "data").unwrap();
            let mut parts = Parts::open(&path).unwrap();
            assert_eq!((parts.len(), parts.next_part()), (4, None));
            assert_eq!(parts.name(), name);
            assert_eq!(io::read_to_string(&mut parts).unwrap(), "data");
        }
        let missing = dir.path().join("missing");
        assert!(matches!(Parts::open(&missing), Err(Error::Io { path, .. }) if path == missing));
    }
}

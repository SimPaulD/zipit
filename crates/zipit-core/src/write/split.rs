//! The unfinished archive on the disk, in one file or in parts of a certain size.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Target;
use crate::names::free_name;
use crate::other::numbered_parts;
use crate::{Error, Result, winfs};

const MOST_PARTS: usize = 9_999;

/// Writes `a.7z.zipit-part`, or `a.7z.zipit-part.001` and so on. Until it is finished,
/// dropping it deletes them.
pub(crate) struct Output {
    name: PathBuf,
    /// The size of each part, if there may be several.
    size: Option<u64>,
    parts: Vec<Part>,
    at: u64,
    len: u64,
}

struct Part {
    file: File,
    // After the file, which has to be closed first.
    path: Unfinished,
}

/// The files that a new archive replaces: a whole one, and all parts from the first one on.
pub(crate) fn existing(out: &Path, is_split: bool) -> Vec<PathBuf> {
    let exists = |path: &PathBuf| path.symlink_metadata().is_ok();
    let parts = (1..).map(|number| part_name(out, number)).take_while(exists);
    let parts = parts.take(if is_split { usize::MAX } else { 0 });
    Some(out.to_path_buf()).filter(exists).into_iter().chain(parts).collect()
}

/// Files with a number at the end that don't follow the first part, like a backup with a
/// year. They aren't ours to replace, but opening the parts beside them would fail.
pub(crate) fn no_parts(out: &Path) -> Vec<PathBuf> {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    let parts: HashSet<_> = existing(out, true).iter().map(|path| lower(path)).collect();
    let mut others = numbered_parts(out);
    others.retain(|path| !parts.contains(&lower(path)));
    others
}

/// Whether there is a file with this name, or anything that looks like a part of it.
pub(crate) fn is_taken(out: &Path) -> bool {
    out.symlink_metadata().is_ok() || !numbered_parts(out).is_empty()
}

/// What a crashed run may have left of this archive.
pub(crate) fn left(out: &Path) -> Vec<PathBuf> {
    let name = unfinished(out);
    [numbered_parts(&name), vec![name]].concat()
}

pub(crate) const UNFINISHED: &str = ".zipit-part";

/// What an unfinished archive is called.
fn unfinished(out: &Path) -> PathBuf {
    with_end(out, UNFINISHED)
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(end);
    name.into()
}

/// The name of a part. The first one is 1.
fn part_name(name: &Path, number: usize) -> PathBuf {
    with_end(name, &format!(".{number:03}"))
}

impl Output {
    /// Replaces what a crashed run may have left, but not files another zipit is writing.
    pub fn create(out: &Path, size: Option<u64>) -> Result<BufWriter<Self>> {
        let name = unfinished(out);
        if size.is_some() {
            for path in numbered_parts(&name) {
                fs::remove_file(&path).map_err(|source| Error::Io { path, source })?;
            }
        }
        let size = size.map(|size| size.max(1));
        let mut output = Self { name, size, parts: Vec::new(), at: 0, len: 0 };
        output.next_part().map_err(|source| Error::Io { path: out.to_path_buf(), source })?;
        Ok(BufWriter::with_capacity(1 << 20, output))
    }

    fn next_part(&mut self) -> io::Result<()> {
        if self.parts.len() == MOST_PARTS {
            return Err(io::Error::other(Error::TooManyParts));
        }
        let path = match self.size {
            Some(_) => part_name(&self.name, self.parts.len() + 1),
            None => self.name.clone(),
        };
        let mut options = File::options();
        let file = options.write(true).create(true).truncate(true).share_mode(0).open(&path)?;
        self.parts.push(Part { file, path: Unfinished(Some(path)) });
        Ok(())
    }

    /// The part with this byte, and where in it that is.
    fn place(&self, at: u64) -> (usize, u64) {
        self.size.map_or((0, at), |size| ((at / size) as usize, at % size))
    }

    /// Makes sure that everything has reached the disk.
    pub fn finish(self) -> io::Result<Finished> {
        for part in &self.parts {
            part.file.sync_all()?;
        }
        let parts = self.parts.into_iter().map(|part| part.path).collect();
        Ok(Finished { parts, len: self.len, is_split: self.size.is_some() })
    }
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let (number, at) = self.place(self.at);
        while self.parts.len() <= number {
            self.next_part()?;
        }
        let room = self.size.map_or(u64::MAX, |size| size - at);
        let data = &data[..data.len().min(usize::try_from(room).unwrap_or(usize::MAX))];
        let Some(part) = self.parts.get(number) else { return Ok(0) };
        let n = part.file.seek_write(data, at)?;
        self.at += n as u64;
        self.len = self.len.max(self.at);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Output {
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

impl Target for BufWriter<Output> {
    fn cut(&mut self, len: u64) -> io::Result<()> {
        self.seek(SeekFrom::Start(len))?;
        let output = self.get_mut();
        output.len = len;
        // The first part always stays, and no other one may be empty.
        let (last, end) = output.place(len.saturating_sub(1));
        output.parts.truncate(last + 1);
        let end = if len == 0 { 0 } else { end + 1 };
        output.parts.last().map_or(Ok(()), |part| part.file.set_len(end))
    }
}

/// A complete archive that doesn't have its name yet. Dropping it deletes the files.
pub(crate) struct Finished {
    parts: Vec<Unfinished>,
    pub len: u64,
    is_split: bool,
}

impl Finished {
    /// The file to open, for now.
    pub fn path(&self) -> &Path {
        self.parts.first().and_then(|part| part.0.as_deref()).unwrap_or(Path::new(""))
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.parts.iter().filter_map(|part| part.0.as_deref())
    }

    /// Replaces the file `out`, which may still be open for reading. If that fails, `out` is
    /// what it was and this archive is deleted.
    pub fn take_place_of(mut self, out: &Path) -> Result<()> {
        const ACCESS_DENIED: i32 = 5;
        let from = self.path().to_path_buf();
        let old = [out.to_path_buf()];
        let replaced = match winfs::replace(&from, out) {
            // Only NTFS can replace a file that is open. All can rename it.
            Err(e) if e.raw_os_error() == Some(ACCESS_DENIED) => {
                swap(std::slice::from_ref(&from), &old, &old).map_err(|(_, e)| e)
            }
            Err(_) => patiently(|| winfs::replace(&from, out)),
            done => done,
        };
        replaced.map_err(|source| Error::Io { path: out.to_path_buf(), source })?;
        // It has another name now, so there is nothing to delete.
        self.parts.iter_mut().for_each(|part| drop(part.0.take()));
        Ok(())
    }

    /// Gives the archive its name and deletes what it replaces. Returns the names of all
    /// parts. If that fails, everything old is still there, and the new files are kept as
    /// they are, because making them may have taken hours.
    pub fn rename_to(self, out: &Path, overwrite: bool) -> Result<Vec<PathBuf>> {
        let from: Vec<_> = self.parts.into_iter().filter_map(|mut part| part.0.take()).collect();
        let to: Vec<_> = match &from[..] {
            [_] => vec![out.to_path_buf()],
            _ => (1..=from.len()).map(|number| part_name(out, number)).collect(),
        };
        let old = if overwrite { existing(out, self.is_split) } else { Vec::new() };
        let result = match (&from[..], &to[..], &old[..]) {
            // In one step, so there is always one of them.
            ([from], [to], [old]) if old == to => {
                patiently(|| winfs::replace(from, to)).map_err(|e| (to.clone(), e))
            }
            _ => swap(&from, &to, &old),
        };
        result.map_err(|(to, e)| {
            let problem = format!(
                "the archive is complete, but could not be renamed to {}: {e}",
                to.display()
            );
            let path = from.first().cloned().unwrap_or_default();
            Error::Io { path, source: io::Error::new(e.kind(), problem) }
        })?;
        Ok(to)
    }
}

/// Renames all of them after moving the old ones out of the way, or none.
fn swap(
    from: &[PathBuf],
    to: &[PathBuf],
    old: &[PathBuf],
) -> std::result::Result<(), (PathBuf, io::Error)> {
    let aside: Vec<_> = old.iter().map(|path| free_name(&with_end(path, ".zipit-old"))).collect();
    let moves: Vec<_> = old.iter().zip(&aside).chain(from.iter().zip(to)).collect();
    for (done, (from, to)) in moves.iter().enumerate() {
        if let Err(e) = patiently(|| winfs::rename_new(from, to)) {
            for (from, to) in moves[..done].iter().rev() {
                // If even this fails, the names still tell what is what.
                let _ = patiently(|| winfs::rename_new(to, from));
            }
            let is_old = done < old.len();
            return Err((if is_old { from } else { to }.to_path_buf(), e));
        }
    }
    for path in aside {
        let _ = patiently(|| winfs::remove(&path));
    }
    Ok(())
}

fn patiently(action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    winfs::patiently(Duration::from_secs(5), action)
}

/// Deletes the file when dropped.
struct Unfinished(Option<PathBuf>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            // Nothing more can be done if this fails; the name shows it is unfinished.
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As on a USB stick, where Windows can't replace a file that is open.
    #[test]
    fn an_open_file_can_be_moved_out_of_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("new"), [dir.path().join("a")]);
        fs::write(&from, "new").unwrap();
        fs::write(&to[0], "old").unwrap();
        let open = File::open(&to[0]).unwrap();
        swap(&[from], &to, &to).unwrap();
        assert_eq!(fs::read(&to[0]).unwrap(), b"new");
        assert_eq!(std::io::read_to_string(&open).unwrap(), "old");
        drop(open);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Like a file in memory, whatever the size of the parts.
    #[test]
    fn writing_seeking_and_cutting() {
        let dir = tempfile::tempdir().unwrap();
        let data = zipit_testkit::noise("split", 5000);
        for size in [None, Some(1), Some(7), Some(1000), Some(1001), Some(9000)] {
            let small = if size == Some(1) { 200 } else { 5000 };
            let data = &data[..small];
            let mut out = Output::create(&dir.path().join("a"), size).unwrap();
            out.write_all(data).unwrap();
            out.seek(SeekFrom::Start(3)).unwrap();
            out.write_all(b"in the middle").unwrap();
            assert_eq!(out.seek(SeekFrom::End(0)).unwrap(), data.len() as u64);
            out.write_all(b"end").unwrap();
            let mut want = [data, b"end"].concat();
            want[3..16].copy_from_slice(b"in the middle");
            for len in [want.len(), 154, 100, 99, 21, 20] {
                out.cut(len as u64).unwrap();
                want.truncate(len);
                out.flush().unwrap();
                let parts = size.map_or(1, |size| len.div_ceil(size as usize));
                assert_eq!(out.get_ref().parts.len(), parts, "{size:?} {len}");
            }
            out.write_all(b"more").unwrap();
            want.extend(b"more");
            let finished = out.into_inner().ok().unwrap().finish().unwrap();
            assert_eq!(finished.len, want.len() as u64);
            let read = finished.parts.iter().flat_map(|p| fs::read(p.0.as_ref().unwrap()).unwrap());
            assert!(read.collect::<Vec<_>>() == want, "{size:?}");
            drop(finished);
            let mut out = Output::create(&dir.path().join("a"), size).unwrap();
            out.write_all(data).unwrap();
            out.cut(0).unwrap();
            assert_eq!(out.get_ref().parts.len(), 1);
            drop(out);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }
}

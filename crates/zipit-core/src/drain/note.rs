//! How far an archive is extracted, in two more streams of its file. Windows keeps them with
//! the file, and deletes them with it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::winfs;

/// The streams are written in turn, so one of them is always whole.
const STREAMS: [&str; 2] = [":zipit.rest1", ":zipit.rest2"];
const MAGIC: &[u8; 8] = b"ZIPREST1";
const HASH: usize = 32;
/// Far more than two of the longest names take.
const LONGEST: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Note {
    /// Goes up with every note.
    pub number: u64,
    /// What the archive holds, so that a note about another one doesn't count.
    pub about: [u8; 32],
    /// In the characters of Windows, which may be no valid text.
    dest: Vec<u16>,
    part: Vec<u16>,
    /// The folder the archive was in.
    home: Vec<u16>,
    pub without_top: bool,
    /// How many steps are done and safe.
    pub step: u64,
    /// The folder has its real name, and only the archive has to go.
    pub finished: bool,
    /// There may have been a newer one, which can't be read any more.
    #[serde(skip)]
    pub unsure: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Found {
    Nothing,
    /// There were notes, but none can be read.
    Unreadable,
    Note(Note),
}

impl Note {
    pub fn new(about: [u8; 32], dest: &Path, part: &Path, without_top: bool) -> Self {
        let (dest, part) = (wide(dest), wide(part));
        Self {
            number: 0,
            about,
            dest,
            part,
            home: Vec::new(),
            without_top,
            step: 0,
            finished: false,
            unsure: false,
        }
    }

    pub fn dest(&self) -> PathBuf {
        OsString::from_wide(&self.dest).into()
    }

    pub fn set_dest(&mut self, dest: &Path) {
        self.dest = wide(dest);
    }

    pub fn part(&self) -> PathBuf {
        OsString::from_wide(&self.part).into()
    }

    /// Replaces the older note of this file, and returns once it is safe on the disk.
    pub fn write(&mut self, archive: &Path) -> io::Result<()> {
        self.number += 1;
        self.unsure = false;
        self.home = wide(&home(archive)?);
        let content = postcard::to_stdvec(self).map_err(io::Error::other)?;
        let hash = blake3::hash(&content);
        let mut file = open(|| File::create(stream(archive, self.number)?))?;
        file.write_all(&[&MAGIC[..], hash.as_bytes(), &content].concat())?;
        file.sync_all()
    }

    /// Looks for the folders where they are if they were moved together with the archive, or if
    /// their drive has another letter now.
    pub fn follow(&mut self, archive: &Path) -> io::Result<()> {
        let (old, new) = (PathBuf::from(OsString::from_wide(&self.home)), home(archive)?);
        if old == new {
            return Ok(());
        }
        let [part, dest] = [self.part(), self.dest()].map(|path| moved(&path, &old, &new));
        let (Some(part), Some(dest)) = (part, dest) else { return Ok(()) };
        if part.is_dir() || (!self.part().is_dir() && dest.is_dir()) {
            (self.part, self.dest) = (wide(&part), wide(&dest));
        }
        Ok(())
    }
}

/// Where `path` is after its surroundings were moved like the folder `old`, which is `new` now.
fn moved(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    // What both end with is not what was renamed.
    let same =
        |(old, new): &(Component, Component)| matches!(old, Component::Normal(_)) && old == new;
    let ends = old.components().rev().zip(new.components().rev());
    let up = ends.take_while(same).count();
    let (old, new) = (old.ancestors().nth(up)?, new.ancestors().nth(up)?);
    path.strip_prefix(old).ok().map(|inside| new.join(inside))
}

fn home(archive: &Path) -> io::Result<PathBuf> {
    let archive = std::path::absolute(archive)?;
    Ok(archive.parent().unwrap_or(&archive).to_path_buf())
}

/// Virus scanners like to look at new files.
fn open(mut open: impl FnMut() -> io::Result<File>) -> io::Result<File> {
    let mut file = None;
    winfs::patiently(Duration::from_secs(2), || {
        file = Some(open()?);
        Ok(())
    })?;
    file.ok_or_else(|| io::ErrorKind::NotFound.into())
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().collect()
}

/// Fails if there is a note that can't be opened now. To take an older one instead would be
/// wrong, because the archive may be freed further than that one says.
pub(crate) fn read(archive: &Path) -> io::Result<Found> {
    Ok(match (read_one(archive, 1)?, read_one(archive, 2)?) {
        // Nothing is freed before the second note, so a first one that was cut short means
        // that nothing has happened yet.
        (None | Some(None), None) => Found::Nothing,
        (Some(Some(note)), None) => Found::Note(note),
        // The first one is only ever missing if there is no second one.
        (None, Some(_)) | (Some(None), Some(None)) => Found::Unreadable,
        (Some(Some(first)), Some(Some(second))) => {
            Found::Note(if first.number > second.number { first } else { second })
        }
        (Some(Some(note)), Some(None)) | (Some(None), Some(Some(note))) => {
            Found::Note(Note { unsure: true, ..note })
        }
    })
}

/// `None` if there is no such stream, and `Some(None)` if it holds no whole note.
fn read_one(archive: &Path, number: u64) -> io::Result<Option<Option<Note>>> {
    /// What drives answer that don't have streams.
    const NO_STREAMS: [i32; 4] = [1, 50, 87, 123];
    let path = stream(archive, number)?;
    let file = match open(|| File::open(&path)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error().is_some_and(|code| NO_STREAMS.contains(&code)) => {
            return Ok(None);
        }
        file => file?,
    };
    let mut content = Vec::new();
    file.take(LONGEST).read_to_end(&mut content)?;
    Ok(Some(parse(&content)))
}

fn parse(content: &[u8]) -> Option<Note> {
    let (hash, content) = content.strip_prefix(MAGIC)?.split_first_chunk::<HASH>()?;
    if blake3::hash(content) != *hash {
        return None;
    }
    postcard::from_bytes(content).ok()
}

/// Takes all notes away.
pub(crate) fn remove(archive: &Path) -> io::Result<()> {
    // The second one first: alone, a first one that can't be read counts as nothing.
    for number in [2, 1] {
        match fs::remove_file(stream(archive, number)?) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn stream(archive: &Path, number: u64) -> io::Result<PathBuf> {
    // Made absolute, because `a:zipit.rest1` would mean drive A.
    let mut name = OsString::from(std::path::absolute(archive)?);
    name.push(STREAMS[if number % 2 == 1 { 0 } else { 1 }]);
    Ok(name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_move_with_the_archive() {
        let cases = [
            (r"C:\a\x\new", r"C:\a\x", r"C:\a\y", Some(r"C:\a\y\new")),
            (r"E:\in\new", r"E:\in", r"F:\in", Some(r"F:\in\new")),
            (r"E:\out\new", r"E:\in", r"F:\in", Some(r"F:\out\new")),
            (r"E:\new", r"E:\", r"F:\", Some(r"F:\new")),
            (r"E:\out\new", r"E:\in", r"E:\moved", None),
            (r"C:\a\in\new", r"C:\a\in", r"D:\b\in", Some(r"D:\b\in\new")),
        ];
        for (path, old, new, expected) in cases {
            let found = moved(Path::new(path), Path::new(old), Path::new(new));
            assert_eq!(found.as_deref(), expected.map(Path::new), "{path}");
        }
    }

    #[test]
    fn the_newest_whole_note_counts() {
        let unsure = |note: &Note| Note { unsure: true, ..note.clone() };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zipit");
        fs::write(&path, "archive").unwrap();
        assert_eq!(read(&path).unwrap(), Found::Nothing);

        let mut note = Note::new([7; 32], Path::new(r"C:\new"), Path::new(r"C:\new.part"), true);
        note.write(&path).unwrap();
        let first = note.clone();
        assert_eq!(read(&path).unwrap(), Found::Note(first.clone()));
        let one = stream(&path, 1).unwrap();
        let whole = fs::read(&one).unwrap();
        fs::write(&one, &whole[..whole.len() - 1]).unwrap();
        assert_eq!(read(&path).unwrap(), Found::Nothing);
        fs::write(&one, &whole).unwrap();

        note.step = 5;
        note.write(&path).unwrap();
        assert_eq!(read(&path).unwrap(), Found::Note(note.clone()));
        let two = stream(&path, 2).unwrap();
        let whole = fs::read(&two).unwrap();
        for len in 0..whole.len() {
            fs::write(&two, &whole[..len]).unwrap();
            assert_eq!(read(&path).unwrap(), Found::Note(unsure(&first)), "{len}");
        }
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] ^= 1;
            fs::write(&two, changed).unwrap();
            assert_eq!(read(&path).unwrap(), Found::Note(unsure(&first)), "{at}");
        }
        fs::write(&one, "").unwrap();
        assert_eq!(read(&path).unwrap(), Found::Unreadable);

        // The third one takes the place of the first.
        fs::write(&two, whole).unwrap();
        note.step = 9;
        note.write(&path).unwrap();
        fs::write(&two, "").unwrap();
        assert_eq!(read(&path).unwrap(), Found::Note(unsure(&note)));
        fs::remove_file(&one).unwrap();
        assert_eq!(read(&path).unwrap(), Found::Unreadable);

        remove(&path).unwrap();
        remove(&path).unwrap();
        assert_eq!(read(&path).unwrap(), Found::Nothing);
        assert_eq!(fs::read(&path).unwrap(), b"archive");
    }
}

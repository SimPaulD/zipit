//! How far an archive is extracted, in two more streams of its file. Windows keeps them with
//! the file, and deletes them with it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
    pub without_top: bool,
    /// How many steps are done and safe.
    pub step: u64,
    /// The folder has its real name, and only the archive has to go.
    pub finished: bool,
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
        Self { number: 0, about, dest, part, without_top, step: 0, finished: false }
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
        let content = postcard::to_stdvec(self).map_err(io::Error::other)?;
        let hash = blake3::hash(&content);
        let mut file = File::create(stream(archive, self.number)?)?;
        file.write_all(&[&MAGIC[..], hash.as_bytes(), &content].concat())?;
        file.sync_all()
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().collect()
}

pub(crate) fn read(archive: &Path) -> Found {
    let [first, second] = [1, 2].map(|number| {
        let mut content = Vec::new();
        let file = File::open(stream(archive, number).ok()?).ok()?;
        Some(file.take(LONGEST).read_to_end(&mut content).ok().and_then(|_| parse(&content)))
    });
    match (first, second) {
        // Nothing is freed before the second note, so a first one that was cut short means
        // that nothing has happened yet.
        (None | Some(None), None) => Found::Nothing,
        (first, second) => {
            let notes = [first, second].into_iter().flatten().flatten();
            notes.max_by_key(|note| note.number).map_or(Found::Unreadable, Found::Note)
        }
    }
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
    fn the_newest_whole_note_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zipit");
        fs::write(&path, "archive").unwrap();
        assert_eq!(read(&path), Found::Nothing);

        let mut note = Note::new([7; 32], Path::new(r"C:\new"), Path::new(r"C:\new.part"), true);
        note.write(&path).unwrap();
        let first = note.clone();
        assert_eq!(read(&path), Found::Note(first.clone()));
        let one = stream(&path, 1).unwrap();
        let whole = fs::read(&one).unwrap();
        fs::write(&one, &whole[..whole.len() - 1]).unwrap();
        assert_eq!(read(&path), Found::Nothing);
        fs::write(&one, &whole).unwrap();

        note.step = 5;
        note.write(&path).unwrap();
        assert_eq!(read(&path), Found::Note(note.clone()));
        let two = stream(&path, 2).unwrap();
        let whole = fs::read(&two).unwrap();
        for len in 0..whole.len() {
            fs::write(&two, &whole[..len]).unwrap();
            assert_eq!(read(&path), Found::Note(first.clone()), "{len}");
        }
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] ^= 1;
            fs::write(&two, changed).unwrap();
            assert_eq!(read(&path), Found::Note(first.clone()), "{at}");
        }
        fs::write(&one, "").unwrap();
        assert_eq!(read(&path), Found::Unreadable);

        // The third one takes the place of the first.
        fs::write(&two, whole).unwrap();
        note.step = 9;
        note.write(&path).unwrap();
        fs::write(&two, "").unwrap();
        assert_eq!(read(&path), Found::Note(note));

        remove(&path).unwrap();
        remove(&path).unwrap();
        assert_eq!(read(&path), Found::Nothing);
        assert_eq!(fs::read(&path).unwrap(), b"archive");
    }
}

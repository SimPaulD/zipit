//! Archives of other programs.
//!
//! Each type has a reader that wraps a library, which only supplies names and data.
//! Everything is written by the [`Sink`](crate::sink::Sink), like the files of a
//! `.zipit` archive.

mod arj;
mod cab;
mod iso;
mod lzh;
mod lzx;
mod old;
pub(crate) mod parts;
mod rar;
pub(crate) mod seven;
pub(crate) mod tar;
mod udf;
mod unix;
mod wim;

pub(crate) use parts::numbered_parts;
pub(crate) use tar::unpacked_size;
pub(crate) mod zip;

use std::any::Any;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::windows::fs::FileExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use self::parts::Parts;
pub use self::parts::is_part_of_archive;
use zeroize::Zeroizing;

use crate::drain::steps::Steps;
use crate::extract::Piece;
use crate::format::{self, Entry, EntryKind};
use crate::program::archive_start;
use crate::safe_path::fold_case;
use crate::{Error, Progress, Result, Skipped, go_on, winfs};

/// What an archive is, by its content. A `.tar.gz` is a [`Kind::Gz`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Zipit,
    Zip,
    SevenZip,
    Rar,
    Tar,
    Gz,
    Bz2,
    Xz,
    Zst,
    Lz4,
    /// Only its name says so.
    Br,
    Lz,
    /// Of the old Unix program `compress`.
    Z,
    /// An image of a CD or DVD.
    Iso,
    Cab,
    /// Images of Windows itself.
    Wim,
    /// Only its name says so.
    Lzma,
    Cpio,
    /// Packages of Linux systems.
    Deb,
    Rpm,
    Lzh,
    Arj,
}

impl Kind {
    /// Whether damage is always noticed. In some types a checksum is optional.
    pub fn has_checksums(self) -> bool {
        !matches!(
            self,
            Kind::Tar
                | Kind::Zst
                | Kind::Lz4
                | Kind::Br
                | Kind::Z
                | Kind::Iso
                | Kind::Cab
                | Kind::Lzma
                | Kind::Cpio
                | Kind::Deb
                | Kind::Rpm
        )
    }

    /// Looks at how the file starts; its name doesn't matter.
    pub fn of(path: &Path) -> io::Result<Option<Kind>> {
        let mut start = Vec::new();
        let mut file = File::open(path)?;
        if archive_start(&file)?.is_some() {
            return Ok(Some(Kind::Zipit));
        }
        file.by_ref().take(TAR_HEADER as u64).read_to_end(&mut start)?;
        let is_image = || is_image(|mark| file.seek_read(mark, iso::MARK_AT));
        Ok(Self::of_start(&start).or_else(|| is_image().then_some(Kind::Iso)))
    }

    /// Like [`of`](Self::of), and goes back to the start. This also finds types that have no
    /// mark but a name.
    pub(crate) fn of_parts(parts: &mut Parts) -> io::Result<Option<Kind>> {
        if let Some(kind) = parts.behind() {
            return Ok(Some(kind));
        }
        let mut start = Vec::new();
        parts.take(TAR_HEADER as u64).read_to_end(&mut start)?;
        parts.rewind()?;
        if let Some(kind) = Self::of_start(&start) {
            return Ok(Some(kind));
        }
        if is_image(|mark| parts.read_at(mark, iso::MARK_AT)) {
            return Ok(Some(Kind::Iso));
        }
        let name = parts.name().to_lowercase();
        let by_name = [(".br", Kind::Br), (".lzma", Kind::Lzma)];
        Ok(by_name.into_iter().find(|(ending, _)| name.ends_with(ending)).map(|(_, kind)| kind))
    }

    fn of_start(start: &[u8]) -> Option<Kind> {
        Some(match start {
            _ if start.starts_with(&format::MAGIC) => Kind::Zipit,
            [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] | [b'P', b'K', 7, 8, ..] => Kind::Zip,
            [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, ..] => Kind::SevenZip,
            [b'R', b'a', b'r', b'!', 0x1a, 7, ..] => Kind::Rar,
            [0x1f, 0x8b, ..] => Kind::Gz,
            [b'B', b'Z', b'h', b'1'..=b'9', ..] => Kind::Bz2,
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Kind::Xz,
            [0x28, 0xb5, 0x2f, 0xfd, ..] | [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => Kind::Zst,
            [4, 0x22, 0x4d, 0x18, ..] | [2, 0x21, 0x4c, 0x18, ..] => Kind::Lz4,
            [b'L', b'Z', b'I', b'P', ..] => Kind::Lz,
            [0x1f, 0x9d, ..] => Kind::Z,
            [b'M', b'S', b'C', b'F', 0, 0, 0, 0, ..] => Kind::Cab,
            [b'M', b'S', b'W', b'I', b'M', 0, 0, 0, ..] => Kind::Wim,
            [0xed, 0xab, 0xee, 0xdb, ..] => Kind::Rpm,
            _ if start.starts_with(b"!<arch>\ndebian-binary") => Kind::Deb,
            _ if unix::is_cpio(start) => Kind::Cpio,
            [_, _, b'-', b'l', b'h' | b'z', _, b'-', ..] => Kind::Lzh,
            [_, _, b'-', b'p', b'm', _, b'-', ..] => Kind::Lzh,
            // The last one says that it is about the archive.
            [0x60, 0xea, _, 0..=10, 30..=255, _, _, _, _, _, 2, ..] => Kind::Arj,
            _ if is_tar(start) => Kind::Tar,
            _ => return None,
        })
    }
}

const TAR_HEADER: usize = 512;

/// An image has its mark far behind its start. Without it, this isn't one, for whatever reason.
fn is_image(read_mark: impl FnOnce(&mut [u8]) -> io::Result<usize>) -> bool {
    let mut mark = [0; 5];
    read_mark(&mut mark).is_ok_and(|len| len == mark.len()) && iso::is_image(mark)
}

/// Old versions have no signature, but every header has the sum of its bytes.
pub(crate) fn is_tar(start: &[u8]) -> bool {
    let Some(header) = start.get(..TAR_HEADER) else { return false };
    if header[257..262] == *b"ustar" {
        return true;
    }
    let stored = header[148..156].iter().filter(|byte| byte.is_ascii_digit());
    let stored = stored.fold(0u32, |sum, digit| sum << 3 | u32::from(digit & 7));
    // The place of the sum itself counts as spaces.
    let sum = |bytes: &[u8]| bytes.iter().map(|&byte| u32::from(byte)).sum::<u32>();
    header[0] != 0 && stored == sum(&header[..148]) + 8 * u32::from(b' ') + sum(&header[156..])
}

/// A date as MS-DOS stored it, in the time zone of whoever made the archive.
fn dos_date(date: u16, time: u16) -> i64 {
    // Each is below 100.
    let bits = |from: u16, at: u32, count: u32| (from >> at & ((1 << count) - 1)) as u8;
    let day = (1980 + (date >> 9), bits(date, 5, 4), bits(date, 0, 5));
    let time = (bits(time, 11, 5), bits(time, 5, 6), 2 * bits(time, 0, 5));
    winfs::local_to_utc_ns(day, time).unwrap_or(NO_DATE)
}

/// Never saved, never shown in a message, and wiped from memory when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(Zeroizing<String>);

impl Password {
    pub fn new(password: String) -> Self {
        Self(Zeroizing::new(password))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Password")
    }
}

/// For [`Entry::modified_ns`], if the archive has no date for the entry.
pub const NO_DATE: i64 = i64::MIN;

/// What a type's `open` returns.
pub(crate) struct Opened {
    /// The size of all its parts, if there are some that [`Parts`] doesn't know.
    pub size: Option<u64>,
    pub entries: Vec<Entry>,
    /// What can't be extracted at all, such as a type of link that Windows doesn't have.
    pub left_out: Vec<Skipped>,
    /// Whether the content of some files needs a password.
    pub locked: bool,
    pub reader: Box<dyn Reader>,
}

pub(crate) trait Reader: Any + Send + Sync {
    /// Whether this password opens the locked files. If not, that's [`Error::WrongPassword`].
    fn check(&self, password: &Password) -> Result<()>;

    /// Like `check`, if the data of only these files is still there.
    fn check_rest(&self, password: &Password, _files: &[usize]) -> Result<()> {
        self.check(password)
    }

    /// Hands the data of the wanted files to [`Run::deliver`].
    ///
    /// [`Error::Damaged`] means that the files not delivered yet can't be read.
    fn read(&self, wanted: &[usize], run: &Run) -> Result<()>;

    /// What happens in which order, for types whose archive can be freed on the way.
    fn steps(&self, _entries: &[Entry]) -> Option<Steps> {
        None
    }
}

/// The size of a file in the archive's list.
pub(crate) fn size_in(entries: &[Entry], entry: usize) -> u64 {
    entries.get(entry).and_then(Entry::file_size).unwrap_or(0)
}

/// Extracting or testing once.
pub(crate) struct Run<'a> {
    pub threads: usize,
    pub memory_limit: u64,
    pub progress: &'a dyn Progress,
    pub password: Option<&'a Password>,
    entries: &'a [Entry],
    handle: &'a (dyn Fn(Piece) -> Result<()> + Sync),
    /// By entry, whether nothing more is expected.
    settled: Vec<AtomicBool>,
    done: Mutex<u64>,
    total: u64,
    /// The size of the archive.
    packed: u64,
}

/// Files are handed on in pieces of this size.
pub(crate) const PIECE: usize = 1 << 20;

/// For what a link leads to, which other programs store as a file's content.
pub(crate) const LONGEST_PATH: u64 = 32 << 10;

pub(crate) const NOT_ON_WINDOWS: &str = "Windows doesn't have this type of file";

pub(crate) const NO_END: &str = "the end is missing, so the file isn't complete";

pub(crate) const TOO_BIG: &str = "it needs more memory than this PC can spare";

pub(crate) const CUT: &str = "the archive is cut short or damaged, so files may be missing";

pub(crate) const NO_ORIGINAL: &str = "the file it is linked to isn't in the archive";

pub(crate) const NOT_READABLE_YET: &str = "it is stored in a way zipit can't read yet";

pub(crate) const DIFFERENT_PASSWORD: &str = "it has a different password";

const TOO_SHORT: &str = "part of its data is missing";
const TOO_LONG: &str = "it has more data than its size says";

impl<'a> Run<'a> {
    pub fn new(
        entries: &'a [Entry],
        (threads, memory_limit): (usize, u64),
        password: Option<&'a Password>,
        packed: u64,
        progress: &'a dyn Progress,
        handle: &'a (dyn Fn(Piece) -> Result<()> + Sync),
    ) -> Self {
        Self {
            threads: threads.max(1),
            memory_limit,
            progress,
            password,
            entries,
            handle,
            settled: entries.iter().map(|_| AtomicBool::new(false)).collect(),
            done: Mutex::new(0),
            total: 0,
            packed,
        }
    }

    /// Reads these files. Whatever the reader leaves out is reported as damaged.
    pub fn read(mut self, reader: &dyn Reader, files: impl Iterator<Item = usize>) -> Result<()> {
        let files: Vec<_> = files.filter(|&i| self.size_of(i).is_some()).collect();
        let sizes = files.iter().filter_map(|&i| self.size_of(i));
        self.total = sizes.fold(0, u64::saturating_add);
        let reason = match guarded(|| reader.read(&files, &self)) {
            Ok(()) => TOO_SHORT.to_owned(),
            Err(Error::Damaged(reason)) => reason,
            Err(e) => return Err(e),
        };
        self.fail(&files, &reason)
    }

    fn size_of(&self, entry: usize) -> Option<u64> {
        self.entries.get(entry)?.file_size()
    }

    /// Hands one file's data to these entries, which all have its size.
    ///
    /// Most libraries compare the checksum when they are asked for more than there is.
    /// A file gets its real name with its last byte, so that has to wait until then.
    pub fn deliver(&self, to: &[usize], data: &mut dyn Read) -> Result<()> {
        let Some(size) = to.first().and_then(|&entry| self.size_of(entry)) else { return Ok(()) };
        let mut buffer = vec![0; size.min(PIECE as u64) as usize];
        let mut offset = 0;
        loop {
            go_on(self.progress)?;
            let expected = (size - offset).min(PIECE as u64) as usize;
            let piece = &mut buffer[..expected];
            match fill(data, piece) {
                Ok(len) if len < expected => return self.fail(to, TOO_SHORT),
                Ok(_) => {}
                Err(e) => return self.damaged(to, e),
            }
            let is_last = offset + expected as u64 == size;
            if is_last {
                match fill(data, &mut [0]) {
                    Ok(0) => {}
                    Ok(_) => return self.fail(to, TOO_LONG),
                    Err(e) => return self.damaged(to, e),
                }
            }
            if expected > 0 {
                for &entry in to {
                    (self.handle)(Piece { entry, offset, data: Ok(piece) })?;
                }
                offset += expected as u64;
                let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
                *done += (expected * to.len()) as u64;
                self.progress.update(*done, self.total, self.packed);
            }
            if is_last {
                self.settle(to);
                return Ok(());
            }
        }
    }

    /// Gives up on those of these files that aren't complete yet.
    pub fn fail(&self, files: &[usize], reason: &str) -> Result<()> {
        for &entry in files {
            if !self.is_settled(entry) {
                (self.handle)(Piece { entry, offset: 0, data: Err(reason) })?;
            }
        }
        self.settle(files);
        Ok(())
    }

    pub fn damaged(&self, files: &[usize], e: io::Error) -> Result<()> {
        // It may be no damage at all, but cancelled in the middle of a read.
        match e.downcast::<Error>() {
            Ok(Error::Damaged(reason)) => self.fail(files, &reason),
            Ok(e) => Err(e),
            Err(e) => self.fail(files, &format!("it is damaged: {e}")),
        }
    }

    fn settle(&self, files: &[usize]) {
        for settled in files.iter().filter_map(|&entry| self.settled.get(entry)) {
            settled.store(true, Ordering::Relaxed);
        }
    }

    fn is_settled(&self, entry: usize) -> bool {
        self.settled.get(entry).is_none_or(|settled| settled.load(Ordering::Relaxed))
    }
}

/// Reads until the buffer is full or there is nothing more, and returns how much there was.
pub(crate) fn fill(data: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buffer.len() {
        match data.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}

/// A library that panics has met something it doesn't understand.
pub(crate) fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(Error::damaged("its data makes no sense")))
}

/// Opens an archive that isn't a `.zipit`.
pub(crate) fn open(
    parts: Parts,
    kind: Kind,
    password: Option<&Password>,
    progress: &dyn Progress,
) -> Result<Opened> {
    match kind {
        Kind::Zip => zip::open(parts, progress),
        Kind::SevenZip => seven::open(parts, password, progress),
        Kind::Tar | Kind::Gz | Kind::Bz2 | Kind::Xz | Kind::Zst => tar::open(parts, kind, progress),
        Kind::Lz4 | Kind::Br | Kind::Lz | Kind::Z | Kind::Lzma => tar::open(parts, kind, progress),
        Kind::Cpio => unix::open_cpio(parts, None, progress),
        Kind::Deb => unix::open_deb(parts, progress),
        Kind::Rpm => unix::open_rpm(parts, progress),
        Kind::Lzh => lzh::open(parts, progress),
        Kind::Arj => arj::open(parts, progress),
        Kind::Rar => rar::open(parts, password, progress),
        Kind::Iso => iso::open(parts, progress),
        Kind::Cab => cab::open(parts, progress),
        Kind::Wim => wim::open(parts, progress),
        Kind::Zipit => Err(Error::NotAnArchive),
    }
}

/// Does `work` for every item, several at once, each thread with its own `start()`. Damage
/// is for `work` to report. Stops after any other error.
pub(crate) fn in_parallel<T: Sync, S>(
    threads: usize,
    items: &[T],
    start: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, &T) -> Result<()> + Sync,
) -> Result<()> {
    let items = Mutex::new(items.iter());
    let failed = Mutex::new(None);
    let run = || {
        let mut state = start();
        loop {
            let stop = failed.lock().unwrap_or_else(PoisonError::into_inner).is_some();
            let item = items.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(item) = item.filter(|_| !stop) else { break };
            if let Err(e) = work(&mut state, item) {
                failed.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(e);
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(run);
        }
        run();
    });
    failed.into_inner().unwrap_or_else(PoisonError::into_inner).map_or(Ok(()), Err)
}

/// Memory that several threads share. One that needs more than there is waits for the others.
pub(crate) struct Room {
    limit: u64,
    left: Mutex<u64>,
    freed: Condvar,
}

impl Room {
    pub fn new(limit: u64) -> Self {
        Self { limit, left: Mutex::new(limit), freed: Condvar::new() }
    }

    /// Takes this much until the result is dropped, or everything if that isn't enough.
    pub fn take(&self, amount: u64) -> impl Drop + '_ {
        struct Taken<'a>(&'a Room, u64);
        impl Drop for Taken<'_> {
            fn drop(&mut self) {
                *self.0.left.lock().unwrap_or_else(PoisonError::into_inner) += self.1;
                self.0.freed.notify_all();
            }
        }
        let amount = amount.min(self.limit);
        let left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        let left = self.freed.wait_while(left, |left| *left < amount);
        *left.unwrap_or_else(PoisonError::into_inner) -= amount;
        Taken(self, amount)
    }
}

/// How much memory lists and decompressors may take.
pub(crate) fn memory_limit() -> u64 {
    winfs::total_ram() / 2
}

/// The entries of an archive, as far as there is memory for them.
pub(crate) struct List {
    pub entries: Vec<Entry>,
    pub left_out: Vec<Skipped>,
    room: u64,
}

impl List {
    pub fn new() -> Self {
        Self { entries: Vec::new(), left_out: Vec::new(), room: memory_limit() }
    }

    pub fn add(&mut self, entry: Entry) -> Result<usize> {
        self.take_room(&entry.path)?;
        self.entries.push(entry);
        Ok(self.entries.len() - 1)
    }

    pub fn leave_out(&mut self, path: &str, reason: &str) -> Result<()> {
        self.take_room(path)?;
        self.left_out.push(Skipped { path: path.into(), reason: reason.to_owned() });
        Ok(())
    }

    fn take_room(&mut self, path: &str) -> Result<()> {
        // The name is needed about four times, here and while extracting.
        let needed = format::ENTRY_MEMORY + 4 * path.len() as u64;
        self.room = self.room.checked_sub(needed).ok_or(Error::NotEnoughMemory)?;
        Ok(())
    }

    /// Windows has different links for files and for folders.
    pub fn find_link_types(&mut self) {
        if !self.entries.iter().any(|entry| matches!(entry.kind, EntryKind::Link { .. })) {
            return;
        }
        // In a sorted list, a folder's contents come right where its own name with a "/" would
        // be. A set of all folders would grow with the square of their depth.
        let in_list = |entry: &Entry| match entry.kind {
            EntryKind::Dir => fold_case(&entry.path) + "/",
            _ => fold_case(&entry.path),
        };
        let mut names: Vec<_> = self.entries.iter().map(in_list).collect();
        names.sort_unstable();
        let is_folder = |path: &str| {
            let path = fold_case(path) + "/";
            let at = names.partition_point(|name| *name < path);
            names.get(at).is_some_and(|name| name.starts_with(&path))
        };
        for entry in &mut self.entries {
            let EntryKind::Link { target, is_dir } = &mut entry.kind else { continue };
            let mut at: Vec<_> =
                parent(&entry.path).map_or(vec![], |path| path.split('/').collect());
            for part in target.split(['/', '\\']) {
                match part {
                    "" | "." => {}
                    ".." => drop(at.pop()),
                    name => at.push(name),
                }
            }
            *is_dir = at.is_empty() || is_folder(&at.join("/"));
        }
    }
}

fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(folder, _)| folder)
}

/// A name from another program in the form of [`Entry::path`]: `./a//b/` becomes `a/b`.
/// What leads outside stays, so that it is refused later.
pub(crate) fn tidy(name: &str) -> String {
    let name = name.strip_prefix('/').filter(|rest| !rest.starts_with('/')).unwrap_or(name);
    if name.starts_with('/') {
        return name.to_owned();
    }
    let parts = name.split('/').filter(|part| !matches!(*part, "" | "."));
    parts.collect::<Vec<_>>().join("/")
}

/// What went wrong while reading an archive's list.
pub(crate) fn problem(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::OutOfMemory {
        return Error::NotEnoughMemory;
    }
    e.downcast::<Error>().unwrap_or_else(|e| Error::damaged(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::CancelAt;
    use crate::{Archive, Existing, ExtractOptions, extract, test_archive};
    use std::fs;
    use std::path::PathBuf;

    #[derive(Clone, Copy)]
    enum End {
        Good,
        Error,
        Panic,
    }

    fn list(entries: &[(&str, EntryKind)]) -> List {
        let mut list = List::new();
        for (path, kind) in entries {
            let (path, kind) = (path.to_string(), kind.clone());
            let entry = Entry { path, kind, modified_ns: 0, readonly: false, hidden: false };
            list.add(entry).unwrap();
        }
        list
    }

    fn link(target: &str) -> EntryKind {
        EntryKind::Link { target: target.into(), is_dir: false }
    }

    #[test]
    fn links_to_folders_are_known() {
        let file = || EntryKind::File { size: 0, runs: vec![] };
        let mut list = list(&[
            ("a/b/file", file()),
            ("empty", EntryKind::Dir),
            ("a-file", file()),
            ("1", link("a")),
            ("2", link("A/B/")),
            ("a/3", link("../empty")),
            ("a/4", link(".")),
            ("a/b/5", link("../..")),
            ("no-6", link("a/b/file")),
            ("no-7", link("a-")),
            ("no-8", link("a/b/fil")),
            ("no-9", link("missing")),
        ]);
        list.find_link_types();
        for entry in &list.entries {
            let EntryKind::Link { is_dir, .. } = entry.kind else { continue };
            assert_eq!(is_dir, !entry.path.starts_with("no-"), "{}", entry.path);
        }
    }

    /// A few hundred bytes in an archive are enough for such a name.
    #[test]
    fn a_link_and_a_name_with_many_folders_need_little_memory() {
        let deep = "a/".repeat(20_000) + "b";
        let mut list = list(&[("1", link("2")), (&deep, EntryKind::Dir)]);
        let start = std::time::Instant::now();
        list.find_link_types();
        assert!(start.elapsed().as_millis() < 100, "{:?}", start.elapsed());
    }

    /// Data that ends well, with an error like a wrong checksum, or with a bug.
    struct Data<'a>(&'a [u8], End);

    impl Read for Data<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match (self.0.is_empty(), self.1) {
                (true, End::Error) => Err(io::Error::other("wrong checksum")),
                (true, End::Panic) => panic!("a bug in a library"),
                _ => self.0.read(buffer),
            }
        }
    }

    /// Delivers these streams, one after the other.
    struct Fake(Vec<(Vec<usize>, Vec<u8>, End)>);

    impl Reader for Fake {
        fn check(&self, password: &Password) -> Result<()> {
            if password.as_str() == "right" { Ok(()) } else { Err(Error::WrongPassword) }
        }
        fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
            assert!(run.password.is_none_or(|password| password.as_str() == "right"));
            for (to, data, end) in &self.0 {
                if to.iter().any(|entry| wanted.contains(entry)) {
                    run.deliver(to, &mut Data(data, *end))?;
                }
            }
            Ok(())
        }
    }

    fn archive(files: &[(&str, u64)], locked: bool, reader: Fake) -> Archive {
        let entry = |&(path, size): &(&str, u64)| Entry {
            path: path.to_owned(),
            kind: EntryKind::File { size, runs: Vec::new() },
            modified_ns: NO_DATE,
            readonly: false,
            hidden: false,
        };
        let entries = files.iter().map(entry).collect();
        let reader = Box::new(reader);
        let opened = Opened { size: None, entries, left_out: Vec::new(), locked, reader };
        Archive::new_other(Path::new("a.zip"), Kind::Zip, 1000, opened)
    }

    /// The names and contents in `dir`.
    fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().into_string().unwrap(), fs::read(e.path()).unwrap()))
            .collect();
        files.sort();
        files
    }

    fn skipped(items: &[Skipped]) -> Vec<(&str, &str)> {
        items.iter().map(|s| (s.path.to_str().unwrap(), s.reason.as_str())).collect()
    }

    #[test]
    fn a_file_that_fails_at_its_very_end_never_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        for size in [3, 2 * PIECE + 3] {
            let new = vec![7; size];
            let streams =
                vec![(vec![0], new.clone(), End::Error), (vec![1], new.clone(), End::Good)];
            let archive =
                archive(&[("bad", size as u64), ("good", size as u64)], false, Fake(streams));
            fs::write(dir.path().join("bad"), "old").unwrap();
            let opts = ExtractOptions { existing: Existing::Overwrite, ..Default::default() };
            let report = extract(&archive, dir.path(), &opts, &()).unwrap();
            let want = [("bad", "it is damaged: wrong checksum")];
            assert_eq!(skipped(&report.skipped), want);
            assert_eq!(files_in(dir.path()), [("bad".into(), b"old".into()), ("good".into(), new)]);
            assert_eq!(skipped(&test_archive(&archive, &()).unwrap()), want);
        }
    }

    #[test]
    fn only_files_of_the_wrong_size_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let data = |len| vec![1; len];
        let streams = [5, 4, 3, 1, 0].into_iter().enumerate();
        let streams = streams.map(|(i, len)| (vec![i], data(len), End::Good)).collect();
        let files = [("more", 4), ("right", 4), ("less", 4), ("not empty", 0), ("empty", 0)];
        let archive = archive(&files, false, Fake(streams));
        let dest = dir.path().join("out");
        let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        let want = [
            ("less", "part of its data is missing"),
            ("more", "it has more data than its size says"),
            ("not empty", "it has more data than its size says"),
        ];
        assert_eq!(skipped(&report.skipped), want);
        assert_eq!((report.files, report.bytes), (2, 4));
        assert_eq!(files_in(&dest), [("empty".into(), data(0)), ("right".into(), data(4))]);
    }

    #[test]
    fn a_bug_in_a_library_is_damage() {
        let dir = tempfile::tempdir().unwrap();
        let stream = |i, end| (vec![i], b"data".to_vec(), end);
        let streams = vec![stream(0, End::Good), stream(1, End::Panic), stream(2, End::Good)];
        let archive = archive(&[("a", 4), ("b", 4), ("c", 4)], false, Fake(streams));
        let dest = dir.path().join("out");
        let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        let want = [("b", "its data makes no sense"), ("c", "its data makes no sense")];
        assert_eq!(skipped(&report.skipped), want);
        assert_eq!(files_in(&dest), [("a".into(), b"data".into())]);
        assert_eq!(skipped(&test_archive(&archive, &()).unwrap()), want);
    }

    #[test]
    fn a_file_that_never_came_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let archive =
            archive(&[("a", 4), ("b", 4)], false, Fake(vec![(vec![0], vec![0; 4], End::Good)]));
        let want = [("b", "part of its data is missing")];
        assert_eq!(skipped(&test_archive(&archive, &()).unwrap()), want);
        let opts = ExtractOptions::default();
        let report = extract(&archive, &dir.path().join("out"), &opts, &()).unwrap();
        assert_eq!(skipped(&report.skipped), want);
    }

    #[test]
    fn one_stream_can_fill_several_files() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![9; PIECE + 1];
        let size = data.len() as u64;
        let archive = archive(
            &[("a", size), ("b", size)],
            false,
            Fake(vec![(vec![0, 1], data.clone(), End::Good)]),
        );
        let dest = dir.path().join("both");
        assert_eq!(extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap().files, 2);
        assert_eq!(files_in(&dest), [("a".into(), data.clone()), ("b".into(), data.clone())]);
        let dest = dir.path().join("one");
        let opts = ExtractOptions { only: vec!["b".into()], ..Default::default() };
        assert_eq!(extract(&archive, &dest, &opts, &()).unwrap().files, 1);
        assert_eq!(files_in(&dest), [("b".into(), data)]);
    }

    #[test]
    fn cancelling_stops_in_the_middle_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let size = 50 * PIECE;
        let archive =
            archive(&[("a", size as u64)], false, Fake(vec![(vec![0], vec![0; size], End::Good)]));
        let dest = dir.path().join("out");
        let result = extract(&archive, &dest, &ExtractOptions::default(), &CancelAt::call(20));
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(files_in(dir.path()).is_empty());
    }

    #[test]
    fn a_locked_archive_wants_the_right_password() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        let archive = archive(&[("a", 1)], true, Fake(vec![(vec![0], vec![0], End::Good)]));
        let extract = || extract(&archive, &dest, &ExtractOptions::default(), &());
        assert!(archive.locked());
        assert!(matches!(extract(), Err(Error::PasswordNeeded)));
        assert!(matches!(test_archive(&archive, &()), Err(Error::PasswordNeeded)));
        let wrong = archive.unlock(&Password::new("wrong".into()));
        assert!(matches!(wrong, Err(Error::WrongPassword)) && archive.locked());
        assert!(!dest.exists());
        archive.unlock(&Password::new("right".into())).unwrap();
        assert!(!archive.locked());
        assert_eq!(extract().unwrap().files, 1);
    }

    #[test]
    fn a_password_is_never_shown() {
        let password = Password::new("secret".into());
        assert!(!format!("{password:?} {:?}", Some(&password)).contains("secret"));
    }

    #[test]
    fn types_are_known_by_their_content() {
        let dir = tempfile::tempdir().unwrap();
        // A header with an old date and no signature, as `tar` wrote before 1988.
        let mut tar = vec![0u8; 512];
        tar[..5].copy_from_slice(b"a.txt");
        tar[124..135].copy_from_slice(b"00000000005");
        tar[148..156].fill(b' ');
        let sum: u32 = tar.iter().map(|&byte| u32::from(byte)).sum();
        tar[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut wrong_sum = tar.clone();
        wrong_sum[0] = b'b';
        let mut posix = vec![0u8; 512];
        posix[257..262].copy_from_slice(b"ustar");
        for (start, want) in [
            (b"ZIPIT\x1a\r\n".to_vec(), Some(Kind::Zipit)),
            (b"PK\x03\x04 and more".to_vec(), Some(Kind::Zip)),
            (b"PK\x05\x06".to_vec(), Some(Kind::Zip)), // empty
            (b"PK\x07\x08PK\x03\x04".to_vec(), Some(Kind::Zip)), // was meant to be split
            (b"7z\xbc\xaf\x27\x1c".to_vec(), Some(Kind::SevenZip)),
            (b"Rar!\x1a\x07\x00".to_vec(), Some(Kind::Rar)),
            (b"Rar!\x1a\x07\x01\x00".to_vec(), Some(Kind::Rar)),
            (b"\x1f\x8b\x08".to_vec(), Some(Kind::Gz)),
            (b"BZh9".to_vec(), Some(Kind::Bz2)),
            (b"\xfd7zXZ\0".to_vec(), Some(Kind::Xz)),
            (b"\x28\xb5\x2f\xfd".to_vec(), Some(Kind::Zst)),
            (b"\x50\x2a\x4d\x18".to_vec(), Some(Kind::Zst)), // starts with a comment
            (b"\x04\x22\x4d\x18".to_vec(), Some(Kind::Lz4)),
            (b"\x02\x21\x4c\x18".to_vec(), Some(Kind::Lz4)), // its first version
            (b"LZIP\x01".to_vec(), Some(Kind::Lz)),
            (b"\x1f\x9d\x90".to_vec(), Some(Kind::Z)),
            (b"MSCF\0\0\0\0".to_vec(), Some(Kind::Cab)),
            (b"MSWIM\0\0\0".to_vec(), Some(Kind::Wim)),
            (b"070701".to_vec(), Some(Kind::Cpio)),
            (b"070708".to_vec(), None),
            (b"!<arch>\ndebian-binary".to_vec(), Some(Kind::Deb)),
            (b"!<arch>\nlibrary".to_vec(), None),
            (b"\xed\xab\xee\xdb".to_vec(), Some(Kind::Rpm)),
            (b"\x20\x00-lh5-".to_vec(), Some(Kind::Lzh)),
            (b"\x20\x00-lx5-".to_vec(), None),
            (b"\x60\xea\x29\0\x1e\x0b\x01\0\x10\0\x02".to_vec(), Some(Kind::Arj)),
            (b"\x60\xea\x29\0\x1e\x0b\x01\0\x10\0\x01".to_vec(), None),
            (tar, Some(Kind::Tar)),
            (posix, Some(Kind::Tar)),
            (wrong_sum, None),
            (vec![0; 512], None),
            (b"hello, this is text".to_vec(), None),
            (b"BZ".to_vec(), None),
            (Vec::new(), None),
        ] {
            let path = dir.path().join("any name.txt");
            fs::write(&path, &start).unwrap();
            assert_eq!(Kind::of(&path).unwrap(), want, "{:?}", &start[..start.len().min(8)]);
        }
        assert!(Kind::of(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn other_files_are_no_archives() {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("a.zip", &b"no zip"[..]),
            ("empty.7z", b""),
            ("a.001", b"text"),
            ("text.br", b"This is only text. There is nothing compressed in it.\r\n"),
            ("empty.br", b""),
            // It begins like one that is empty.
            ("more.br", b"\x06 and more"),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, content).unwrap();
            let result = Archive::open(&path);
            assert!(matches!(result, Err(Error::NotAnArchive)), "{name}: {:?}", result.err());
        }
        let missing: PathBuf = dir.path().join("missing.zip");
        assert!(matches!(Archive::open(&missing), Err(Error::Io { path, .. }) if path == missing));
    }

    #[test]
    fn work_stops_after_an_error() {
        let done = Mutex::new(Vec::new());
        let result = in_parallel(
            1,
            &[1, 2, 3, 4],
            || 10,
            |state, item| {
                *state += item;
                done.lock().unwrap().push(*state);
                if *item == 2 { Err(Error::Cancelled) } else { Ok(()) }
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(*done.lock().unwrap(), [11, 13]);
        let sum = Mutex::new(0);
        let add = |_: &mut (), item: &i32| {
            *sum.lock().unwrap() += item;
            Ok(())
        };
        in_parallel(4, &[1; 100], || (), add).unwrap();
        assert_eq!(*sum.lock().unwrap(), 100);
    }

    #[test]
    fn memory_is_shared_by_taking_turns() {
        let room = Room::new(10);
        let used = Mutex::new((0, 0));
        let change = |by: i32| {
            let mut used = used.lock().unwrap();
            used.0 += by;
            used.1 = used.1.max(used.0);
        };
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for amount in [4, 10, 6, 1000, 1] {
                        let _taken = room.take(amount);
                        change(amount.min(10) as i32);
                        thread::yield_now();
                        change(-(amount.min(10) as i32));
                    }
                });
            }
        });
        assert_eq!(used.lock().unwrap().0, 0);
        assert!(used.lock().unwrap().1 <= 10);
        assert_eq!(*room.left.lock().unwrap(), 10);
    }
}

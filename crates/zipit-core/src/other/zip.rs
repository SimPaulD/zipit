//! `.zip`, with everything the many programs that make them have come up with.

use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use zeroize::Zeroizing;
use zip::result::{ZipError, ZipResult};
use zip::{CompressionMethod, ZipArchive};

use super::parts::Parts;
use super::{
    DIFFERENT_PASSWORD, LONGEST_PATH, List, NO_DATE, NO_END, NOT_ON_WINDOWS, Opened, Password,
    Reader, Room, Run, TOO_LONG, fill, guarded, in_parallel, memory_limit, problem, tidy,
};
use crate::drain::steps::{Step, Steps};
use crate::format::{Entry, EntryKind};
use crate::other::size_in;
use crate::{Error, Progress, Result, go_on, winfs};

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    check_end(&mut parts)?;
    let mut archive = ZipArchive::new(parts.clone()).map_err(list_problem)?;
    let mut list = List::new();
    let (mut files, mut locked) = (Vec::new(), Vec::new());
    let (mut numbers, mut nameless) = (Vec::new(), Vec::new());
    for number in 0..archive.len() {
        go_on(progress)?;
        let item = Item::read(&archive, number, &mut parts).map_err(list_problem)?;
        if item.path.is_empty() {
            nameless.push(number);
            continue;
        }
        let mut entry = Entry {
            path: item.path,
            kind: EntryKind::Dir,
            modified_ns: item.modified_ns,
            readonly: item.attributes & READONLY != 0,
            hidden: item.attributes & HIDDEN != 0,
        };
        match item.kind {
            ItemKind::Dir => drop(list.add(entry)?),
            ItemKind::Special => list.leave_out(&entry.path, NOT_ON_WINDOWS)?,
            ItemKind::Link => match link_target(&mut archive, number) {
                Ok(target) => {
                    entry.kind = EntryKind::Link { target, is_dir: false };
                    list.add(entry)?;
                }
                Err(e) => list.leave_out(&entry.path, &reason(&e))?,
            },
            ItemKind::File => {
                entry.kind = EntryKind::File { size: item.size, runs: Vec::new() };
                let place = Place { entry: list.add(entry)?, number, start: item.start };
                if item.is_locked {
                    locked.push((item.size == 0, item.packed, number));
                }
                files.push(place);
            }
        }
        if numbers.len() < list.entries.len() {
            numbers.push(number);
        }
    }
    list.find_link_types();
    locked.sort_unstable();
    let is_locked = !locked.is_empty();
    // Empty files prove little about a password. They only count if there are no others.
    let only_empty = locked.first().is_some_and(|&(is_empty, ..)| is_empty);
    let locked = locked.into_iter().filter(|&(is_empty, ..)| is_empty == only_empty);
    let locked = locked.map(|(.., number)| number).take(50).collect();
    let encoding = AtomicUsize::new(0);
    let reader = Box::new(ZipReader { parts, archive, files, numbers, nameless, locked, encoding });
    Ok(Opened {
        size: None,
        entries: list.entries,
        left_out: list.left_out,
        locked: is_locked,
        reader,
    })
}

/// Looks at the end of the file, where the list is announced.
fn check_end(parts: &mut Parts) -> Result<()> {
    const END: usize = 22;
    const LONGEST_COMMENT: u64 = 0xffff;
    /// What the library needs for a file, without its name.
    const FILE_MEMORY: u64 = 700;
    let start = parts.len().saturating_sub(END as u64 + LONGEST_COMMENT + 100);
    parts.seek(SeekFrom::Start(start)).map_err(problem)?;
    let mut tail = Vec::new();
    parts.read_to_end(&mut tail).map_err(problem)?;
    let ends = tail.windows(END).rposition(|end| end.starts_with(b"PK\x05\x06"));
    let Some(at) = ends else {
        if let Some(next) = parts.next_part() {
            return Err(Error::MissingPart(next));
        }
        // The first part of one that was split says so at its start.
        let mut first = [0; 4];
        parts.rewind().map_err(problem)?;
        parts.read_exact(&mut first).map_err(problem)?;
        return Err(if first == *b"PK\x07\x08" { split() } else { Error::damaged(NO_END) });
    };
    let number =
        |bytes: &[u8]| bytes.iter().rev().fold(0, |number, &byte| number << 8 | u64::from(byte));
    let disk = number(&tail[at + 4..at + 6]);
    let (mut count, mut size) = (number(&tail[at + 10..at + 12]), number(&tail[at + 12..at + 16]));
    let mut disks = if disk == 0xffff { 1 } else { disk + 1 };
    // Archives with many files or more than 4 GB have two more records before it.
    if let Some(big) = at.checked_sub(20 + 56).map(|big| &tail[big..at])
        && big.starts_with(b"PK\x06\x06")
        && big[56..].starts_with(b"PK\x06\x07")
    {
        (count, size) = (number(&big[32..40]), number(&big[40..48]));
        disks = number(&big[72..76]);
    }
    if disks > 1 {
        return Err(split());
    }
    let size = size.min(parts.len());
    let memory = count.min(size / 46) * FILE_MEMORY + 3 * size;
    if memory > memory_limit() { Err(Error::NotEnoughMemory) } else { Ok(()) }
}

fn split() -> Error {
    Error::NotSupported("archives that are split this way".into())
}

pub(crate) fn list_problem(e: ZipError) -> Error {
    match e {
        ZipError::Io(e) => problem(e),
        e => Error::damaged(e.to_string()),
    }
}

const READONLY: u32 = 1;
const HIDDEN: u32 = 2;
const DIRECTORY: u32 = 0x10;

enum ItemKind {
    File,
    Dir,
    Link,
    /// Such as a pipe or a device.
    Special,
}

struct Item {
    path: String,
    kind: ItemKind,
    size: u64,
    packed: u64,
    start: u64,
    modified_ns: i64,
    /// Those of Windows.
    attributes: u32,
    is_locked: bool,
}

impl Item {
    fn read(archive: &ZipArchive<Parts>, number: usize, list: &mut Parts) -> ZipResult<Self> {
        let file = archive.by_index_data(number)?;
        let name = file.name_raw();
        let name = str::from_utf8(name).map_or_else(|_| winfs::from_oem(name), str::to_owned);
        // Windows programs should use `/` too, but not all do.
        let name = name.replace('\\', "/");
        let mode = file.unix_mode().unwrap_or(0) & 0o170_000;
        let is_unix = u32::from(u8::from(file.system())) == 3;
        let attributes = if is_unix { 0 } else { file.external_attributes() };
        let kind = match mode {
            _ if name.ends_with('/') => ItemKind::Dir,
            0o120_000 => ItemKind::Link,
            0o010_000 | 0o020_000 | 0o060_000 | 0o140_000 => ItemKind::Special,
            _ if attributes & DIRECTORY != 0 && file.size() == 0 => ItemKind::Dir,
            _ => ItemKind::File,
        };
        let date = file.last_modified();
        let local = || {
            let (date, time) =
                date.map(|d| ((d.year(), d.month(), d.day()), (d.hour(), d.minute(), d.second())))?;
            winfs::local_to_utc_ns(date, time)
        };
        let exact = exact_date(list, file.central_header_start())?;
        Ok(Self {
            path: tidy(&name),
            kind,
            size: file.size(),
            packed: file.compressed_size(),
            start: file.header_start(),
            modified_ns: exact.or_else(local).unwrap_or(NO_DATE),
            attributes,
            is_locked: file.encrypted(),
        })
    }
}

/// The date in the extra fields of a file in the list. Unlike the usual one, it knows its
/// time zone.
fn exact_date(list: &mut Parts, at: u64) -> io::Result<Option<i64>> {
    const HEADER: usize = 46;
    let mut header = [0; HEADER];
    list.seek(SeekFrom::Start(at))?;
    list.read_exact(&mut header)?;
    let number = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let mut extra = vec![0; number(30).into()];
    if extra.is_empty() {
        return Ok(None);
    }
    list.seek(SeekFrom::Current(number(28).into()))?;
    list.read_exact(&mut extra)?;
    let mut date = None;
    let mut rest = &extra[..];
    while let [a, b, c, d, after @ ..] = rest {
        let len = usize::from(u16::from_le_bytes([*c, *d]));
        let Some((field, after)) = after.split_at_checked(len) else { break };
        match (u16::from_le_bytes([*a, *b]), field) {
            // The one of Windows is finer.
            (0x000a, [_, _, _, _, 1, 0, 24, 0, time @ ..]) => {
                let time = time.first_chunk().map(|time| u64::from_le_bytes(*time));
                date = time.filter(|&time| time > 0).and_then(winfs::file_time_to_ns).or(date);
                break;
            }
            (0x5455, [flags, time @ ..]) if flags & 1 != 0 => {
                let time = time.first_chunk().map(|time| i32::from_le_bytes(*time));
                date = time.map(|seconds| i64::from(seconds) * 1_000_000_000);
            }
            _ => {}
        }
        rest = after;
    }
    Ok(date)
}

fn link_target(archive: &mut ZipArchive<Parts>, number: usize) -> ZipResult<String> {
    let file = archive.by_index(number)?;
    let mut target = Vec::new();
    file.take(LONGEST_PATH).read_to_end(&mut target)?;
    String::from_utf8(target).map_err(|_| ZipError::InvalidArchive("its target is no text".into()))
}

/// Says why a file can't be extracted.
fn reason(e: &ZipError) -> String {
    match e {
        ZipError::CompressionMethodNotSupported(method) => {
            format!("it is compressed in a way zipit can't read (method {method})")
        }
        ZipError::InvalidPassword => DIFFERENT_PASSWORD.into(),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => {
            "it is a link that needs a password".into()
        }
        e => format!("it is damaged: {e}"),
    }
}

/// Where the data of an entry is.
#[derive(Clone, Copy)]
struct Place {
    entry: usize,
    /// In the archive's own list.
    number: usize,
    start: u64,
}

pub(crate) struct ZipReader {
    pub parts: Parts,
    pub archive: ZipArchive<Parts>,
    /// In the order of the entries.
    files: Vec<Place>,
    /// The number of each entry in the archive's own list.
    pub numbers: Vec<usize>,
    /// Those that have no entry, because their name is nothing or `/`.
    pub nameless: Vec<usize>,
    /// Some files that need a password, starting with the small ones.
    locked: Vec<usize>,
    /// Which one of [`encodings`] the password is in.
    encoding: AtomicUsize,
}

/// How different programs turn a password into bytes.
fn encodings(password: &Password) -> Vec<Vec<u8>> {
    let mut all = vec![password.as_str().as_bytes().to_vec()];
    all.extend(winfs::to_old_encodings(password.as_str()));
    all.dedup();
    all
}

impl Reader for ZipReader {
    fn check(&self, password: &Password) -> Result<()> {
        self.check_with(password, &self.locked)
    }

    fn check_rest(&self, password: &Password, files: &[usize]) -> Result<()> {
        let files: HashSet<_> = files.iter().collect();
        let left = self.files.iter().filter(|place| files.contains(&place.entry));
        let locked = left.filter_map(|place| {
            let file = self.archive.by_index_data(place.number).ok()?;
            let sort = (file.size() == 0, file.compressed_size(), place.number);
            file.encrypted().then_some(sort)
        });
        let mut locked: Vec<_> = locked.collect();
        locked.sort_unstable();
        let locked: Vec<_> = locked.into_iter().map(|(.., number)| number).take(50).collect();
        // Without any, there is nothing it could be wrong for.
        if locked.is_empty() { Ok(()) } else { self.check_with(password, &locked) }
    }

    /// Everything between a file's start and the next one belongs to it. The type is known by
    /// the first bytes, and where links lead is read when the archive is opened.
    #[allow(clippy::single_range_in_vec_init)]
    fn steps(&self, entries: &[Entry]) -> Option<Steps> {
        let len = self.parts.len();
        let list_at = self.archive.central_directory_start().min(len);
        let archive = self.archive.clone();
        let start_of = |number| Some(archive.by_index_data(number).ok()?.header_start());
        let mut starts: Vec<_> = (0..self.archive.len()).map(start_of).collect::<Option<_>>()?;
        starts.push(list_at);
        starts.sort_unstable();
        let mut files = self.files.clone();
        files.sort_unstable_by_key(|place| place.start);
        let step = |place: &Place| {
            let next = starts.partition_point(|&start| start <= place.start);
            let end = starts.get(next).copied().unwrap_or(list_at).min(list_at);
            Step {
                files: vec![place.entry],
                needs: vec![place.start.min(end)..end],
                writes: size_in(entries, place.entry),
                ..Step::default()
            }
        };
        let keep = vec![0..4.min(len), list_at..len];
        Some(Steps { list: files.iter().map(step).collect(), keep })
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let place = |&entry: &usize| {
            let at = self.files.binary_search_by_key(&entry, |place| place.entry).ok()?;
            self.files.get(at).copied()
        };
        let mut wanted: Vec<_> = wanted.iter().filter_map(place).collect();
        wanted.sort_unstable_by_key(|place| place.start);
        let encodings = run.password.map(encodings).unwrap_or_default();
        let password = encodings.get(self.encoding.load(Ordering::Relaxed));
        let password = password.map(Vec::as_slice);
        let room = Room::new(run.memory_limit);
        let threads = run.threads.min(wanted.len());
        in_parallel(
            threads,
            &wanted,
            || self.archive.clone(),
            |archive, place| {
                let deliver = || {
                    if password.is_some() && self.is_cut(archive, place) {
                        return run.fail(&[place.entry], TOO_LONG);
                    }
                    let _memory = room.take(memory_needed(archive, place.number));
                    match open_file(archive, place.number, password) {
                        Ok(mut file) => run.deliver(&[place.entry], &mut file),
                        Err(ZipError::Io(e)) => run.damaged(&[place.entry], e),
                        Err(e) => run.fail(&[place.entry], &reason(&e)),
                    }
                };
                match guarded(deliver) {
                    Err(Error::Damaged(why)) => {
                        run.fail(&[place.entry], &format!("it is damaged: {why}"))
                    }
                    result => result,
                }
            },
        )
    }
}

type ZipFile<'a> = zip::read::ZipFile<'a, Parts>;

fn open_file<'a>(
    archive: &'a mut ZipArchive<Parts>,
    number: usize,
    password: Option<&[u8]>,
) -> ZipResult<ZipFile<'a>> {
    #[allow(deprecated)] // the only way to ask for it
    if let CompressionMethod::Unsupported(method) = archive.by_index_data(number)?.compression() {
        return Err(ZipError::CompressionMethodNotSupported(method));
    }
    match password {
        Some(password) => archive.by_index_decrypt(number, password),
        None => archive.by_index(number),
    }
}

/// An upper limit for one file. The library never uses a larger dictionary than the file.
fn memory_needed(archive: &ZipArchive<Parts>, number: usize) -> u64 {
    let Ok(file) = archive.by_index_data(number) else { return 0 };
    let most = match file.compression() {
        CompressionMethod::Lzma => file.size().min(4 << 30),
        CompressionMethod::Xz => 4 << 30,
        CompressionMethod::Ppmd => 256 << 20,
        CompressionMethod::Zstd => 128 << 20,
        _ => 0,
    };
    most + (8 << 20)
}

impl ZipReader {
    /// The bytes that this password stands for in this archive.
    pub fn password_bytes(&self, password: &Password) -> Zeroizing<Vec<u8>> {
        let mut all = encodings(password);
        Zeroizing::new(all.swap_remove(self.encoding.load(Ordering::Relaxed).min(all.len() - 1)))
    }

    /// Files with AES have no checksum of their content, and the library ignores what
    /// follows after the size in the list. But that size also stands before the data.
    fn is_cut(&self, archive: &mut ZipArchive<Parts>, place: &Place) -> bool {
        /// Set if the sizes were unknown when the data was written.
        const SIZES_FOLLOW: u8 = 8;
        /// Stands for a size that is somewhere else.
        const IS_LARGE: u32 = u32::MAX;
        let Ok(file) = archive.by_index_data(place.number) else { return false };
        let mut header = [0; 26];
        let len = self.parts.read_at(&mut header, place.start).unwrap_or(0);
        let [.., a, b, c, d] = header;
        let size = u32::from_le_bytes([a, b, c, d]);
        file.encrypted()
            && len == header.len()
            && header[6] & SIZES_FOLLOW == 0
            && size != IS_LARGE
            && u64::from(size) > file.size()
    }

    /// Finds out how the password was turned into bytes, by some locked files.
    fn check_with(&self, password: &Password, locked: &[usize]) -> Result<()> {
        for (number, password) in encodings(password).iter().enumerate() {
            if self.opens_any(password, locked)? {
                self.encoding.store(number, Ordering::Relaxed);
                return Ok(());
            }
        }
        Err(Error::WrongPassword)
    }

    /// Whether some file can be read with this password. They may have different ones.
    fn opens_any(&self, password: &[u8], locked: &[usize]) -> Result<bool> {
        let mut archive = self.archive.clone();
        let mut left = 16 << 20;
        for &number in locked {
            let is_aes =
                archive.by_index_data(number).is_ok_and(|file| file.version_needed() == 51);
            let mut file = match open_file(&mut archive, number, Some(password)) {
                Ok(file) => file,
                // With a password that is right as far as anyone can tell.
                Err(ZipError::CompressionMethodNotSupported(_)) => return Ok(true),
                Err(ZipError::InvalidPassword) => continue,
                Err(ZipError::Io(e)) => match problem(e) {
                    e @ Error::Io { .. } => return Err(e),
                    _ => continue,
                },
                Err(_) => continue,
            };
            // The check for AES is good enough, and damage gets reported later.
            if is_aes {
                return Ok(true);
            }
            // The other one lets 1 in 256 wrong passwords pass.
            let mut buffer = vec![0; 64 << 10];
            loop {
                match fill(&mut file, &mut buffer) {
                    Ok(len) if len == buffer.len() && left > 0 => left -= len.min(left),
                    Ok(_) => return Ok(true),
                    Err(e) => match problem(e) {
                        e @ Error::Io { .. } => return Err(e),
                        _ => break,
                    },
                }
            }
        }
        Ok(false)
    }
}

//! `.iso`, the content of a CD or DVD.
//!
//! An image can hold several lists of the same files. UDF is the best one; the others are
//! the original ISO 9660 with short names and its two extensions: Rock Ridge, with everything
//! that Unix knows about a file, and Joliet, with long names.

use std::collections::BTreeSet;
use std::io::{self, Read, Seek, SeekFrom};

use super::parts::Parts;
use super::{
    CUT, List, NO_DATE, NOT_ON_WINDOWS, NOT_READABLE_YET, Opened, Password, Reader, Run, TOO_SHORT,
    in_parallel, memory_limit, problem, udf,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on, winfs};

pub(super) const SECTOR: u64 = 2048;

/// Where the first mark of an image is. Everything before it can be anything.
pub(super) const MARK_AT: u64 = 16 * SECTOR + 1;

pub(super) fn is_image(mark: [u8; 5]) -> bool {
    matches!(&mark, b"CD001" | b"BEA01")
}

pub(super) const NO_NAME: &str = "its name is damaged";

const TWICE: &str = "the same folder is also somewhere else in the image";

/// Some data of a file, or only zeros.
#[derive(Clone, Copy)]
pub(super) struct Extent {
    pub at: Option<u64>,
    pub len: u64,
}

/// Reads one extent after the other.
pub(super) struct Extents<'a> {
    parts: &'a mut Parts,
    now: Extent,
    next: std::slice::Iter<'a, Extent>,
}

impl<'a> Extents<'a> {
    pub fn new(parts: &'a mut Parts, extents: &'a [Extent]) -> Self {
        Self { parts, now: Extent { at: None, len: 0 }, next: extents.iter() }
    }
}

impl Read for Extents<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.now.len == 0 {
            let Some(next) = self.next.next() else { return Ok(0) };
            self.now = *next;
        }
        let most = usize::try_from(self.now.len).map_or(buffer.len(), |len| len.min(buffer.len()));
        let buffer = &mut buffer[..most];
        let n = match &mut self.now.at {
            None => {
                buffer.fill(0);
                most
            }
            Some(at) => {
                self.parts.seek(SeekFrom::Start(*at))?;
                let n = self.parts.read(buffer)?;
                *at = at.saturating_add(n as u64);
                n
            }
        };
        self.now.len -= n as u64;
        Ok(n)
    }
}

/// What was found so far.
pub(super) struct Found {
    pub list: List,
    /// In the order of the entries.
    files: Vec<(usize, Vec<Extent>)>,
    /// Where the lists of folders are that were read already.
    folders: BTreeSet<u64>,
    /// How many more bytes the lists may have. In a good image they don't overlap.
    room: u64,
    /// How many more extents there is memory for.
    extents: u64,
}

impl Found {
    fn new(parts: &Parts) -> Self {
        Self {
            list: List::new(),
            files: Vec::new(),
            folders: BTreeSet::new(),
            room: parts.len().saturating_mul(2),
            extents: memory_limit() / 4 / size_of::<Extent>() as u64,
        }
    }

    /// Before reading this much of a list.
    pub fn take_room(&mut self, len: u64) -> Result<()> {
        let left = self.room.checked_sub(len);
        self.room = left.ok_or_else(|| Error::damaged("its lists of files overlap"))?;
        Ok(())
    }

    pub fn file(&mut self, mut entry: Entry, size: u64, mut extents: Vec<Extent>) -> Result<()> {
        // Those of empty files can lead anywhere.
        extents.retain(|extent| extent.len > 0);
        // Files are only believed to be huge if there is a place for everything.
        if extents.iter().map(|extent| extent.len).fold(0, u64::saturating_add) != size {
            return self.list.leave_out(&entry.path, TOO_SHORT);
        }
        let left = self.extents.checked_sub(extents.len() as u64);
        self.extents = left.ok_or(Error::NotEnoughMemory)?;
        entry.kind = EntryKind::File { size, runs: Vec::new() };
        self.files.push((self.list.add(entry)?, extents));
        Ok(())
    }

    pub fn is_new_folder(&mut self, list_at: u64) -> bool {
        self.folders.insert(list_at)
    }

    /// Returns whether to read its list, which is here and must be read only once.
    pub fn folder(&mut self, entry: Entry, list_at: u64) -> Result<bool> {
        let is_new = self.is_new_folder(list_at);
        if !is_new {
            self.list.leave_out(&entry.path, TWICE)?;
        }
        self.list.add(entry)?;
        Ok(is_new)
    }

    fn opened(mut self, parts: Parts) -> Opened {
        self.list.find_link_types();
        Opened {
            size: None,
            entries: self.list.entries,
            left_out: self.list.left_out,
            locked: false,
            reader: Box::new(ImageReader { parts, files: self.files }),
        }
    }
}

struct ImageReader {
    parts: Parts,
    files: Vec<(usize, Vec<Extent>)>,
}

impl Reader for ImageReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let file = |&entry: &usize| {
            let at = self.files.binary_search_by_key(&entry, |file| file.0).ok()?;
            self.files.get(at)
        };
        let mut wanted: Vec<_> = wanted.iter().filter_map(file).collect();
        wanted.sort_by_key(|(_, extents)| extents.first().and_then(|extent| extent.at));
        in_parallel(
            run.threads.min(wanted.len()),
            &wanted,
            || self.parts.clone(),
            |parts, (entry, extents)| {
                // Without this, a file that claims to be huge is written as far as it goes.
                let is_cut = |extent: &Extent| {
                    extent.at.is_some_and(|at| at.saturating_add(extent.len) > parts.len())
                };
                if extents.iter().any(is_cut) {
                    return run.fail(&[*entry], CUT_OFF);
                }
                run.deliver(&[*entry], &mut Extents::new(parts, extents))
            },
        )
    }
}

const CUT_OFF: &str = "its data is outside the image, so the image isn't complete";

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    let volumes = Volumes::read(&mut parts).map_err(problem)?;
    if volumes.is_udf {
        let mut found = Found::new(&parts);
        match udf::list(&mut parts, &mut found, progress) {
            Ok(()) => return Ok(found.opened(parts)),
            Err(Error::Damaged(_) | Error::NotSupported(_)) if volumes.plain.is_some() => {}
            Err(e) => return Err(e),
        }
    }
    let plain = volumes.plain.ok_or_else(|| Error::damaged("it has no list of files"))?;
    let unix = unix_skip(&mut parts, &plain).map_err(problem)?;
    let mut list = |volume: Volume, names| {
        let mut found = Found::new(&parts);
        let walk = Walk { parts: &mut parts, found: &mut found, block: volume.block, names };
        walk.all(volume.root, progress).map(|()| found)
    };
    let found = match (unix, volumes.joliet) {
        (Some(skip), None) => list(plain, Names::Unix { skip })?,
        (Some(skip), Some(joliet)) => match list(plain, Names::Unix { skip })? {
            // A program couldn't write some letters there.
            found if found.list.entries.iter().any(|entry| entry.path.contains('?')) => {
                list(joliet, Names::Joliet)?
            }
            found => found,
        },
        (None, Some(joliet)) => list(joliet, Names::Joliet)?,
        (None, None) => list(plain, Names::Short)?,
    };
    Ok(found.opened(parts))
}

#[derive(Default)]
struct Volumes {
    is_udf: bool,
    plain: Option<Volume>,
    joliet: Option<Volume>,
}

struct Volume {
    /// How long a block is. All places are numbers of blocks.
    block: u64,
    root: Record,
}

impl Volumes {
    fn read(parts: &mut Parts) -> io::Result<Self> {
        // There are never more than a few.
        const MOST: u64 = 64;
        let mut volumes = Self::default();
        for number in 16..16 + MOST {
            let mut sector = [0; SECTOR as usize];
            parts.seek(SeekFrom::Start(number * SECTOR))?;
            if parts.read_exact(&mut sector).is_err() {
                break;
            }
            match (&sector[1..6], sector[0]) {
                (b"CD001", 1) if volumes.plain.is_none() => volumes.plain = volume(&sector),
                (b"CD001", 2) if matches!(&sector[88..91], b"%/@" | b"%/C" | b"%/E") => {
                    volumes.joliet = volume(&sector);
                }
                (b"NSR02" | b"NSR03", _) => volumes.is_udf = true,
                (b"CD001" | b"BEA01" | b"TEA01" | b"BOOT2" | b"CDW02", _) => {}
                _ => break,
            }
        }
        Ok(volumes)
    }
}

fn volume(sector: &[u8]) -> Option<Volume> {
    let block = u64::from(u16::from_le_bytes([sector[128], sector[129]]));
    let root = Record::parse(&sector[156..190])?;
    matches!(block, 512 | 1024 | 2048).then_some(Volume { block, root })
}

/// One line in the list of a folder.
struct Record {
    /// The block where the data starts, and how long it is.
    at: u32,
    len: u32,
    modified_ns: i64,
    flags: u8,
    /// The data is in many places with gaps.
    has_gaps: bool,
    name: Vec<u8>,
    /// For extensions such as Rock Ridge.
    extra: Vec<u8>,
}

impl Record {
    const HIDDEN: u8 = 1;
    const FOLDER: u8 = 2;
    /// Belongs to the file with the same name, for old Macs.
    const ASSOCIATED: u8 = 4;
    /// The next one is a part of the same file.
    const GOES_ON: u8 = 0x80;

    /// Without what follows after its end.
    fn parse(bytes: &[u8]) -> Option<Self> {
        const NAME: usize = 33;
        let record = bytes.get(..usize::from(*bytes.first()?))?;
        let number = |at: usize| Some(u32::from_le_bytes(*record.get(at..)?.first_chunk()?));
        let name_len = usize::from(*record.get(NAME - 1)?);
        let name_end = NAME + name_len;
        Some(Self {
            at: number(2)?.checked_add((*record.get(1)?).into())?,
            len: number(10)?,
            modified_ns: short_date(record.get(18..25)?),
            flags: record[25],
            has_gaps: record[26] != 0 || record[27] != 0,
            name: record.get(NAME..name_end)?.to_vec(),
            extra: record.get(name_end.next_multiple_of(2)..).unwrap_or_default().to_vec(),
        })
    }

    /// The first two of every folder are itself and the one it is in.
    fn is_own(&self) -> bool {
        matches!(self.name[..], [] | [0 | 1])
    }
}

/// Year, month, day, hour, minute, second and time zone, one byte each.
fn short_date(date: &[u8]) -> i64 {
    let &[year, month, day, hour, minute, second, zone] = date else { return NO_DATE };
    let day = (1900 + i64::from(year), month, day);
    utc_ns(day, (hour, minute, second), 15 * i64::from(zone as i8)).unwrap_or(NO_DATE)
}

/// Nanoseconds since 1970, from the time on a clock that is `ahead` minutes ahead of UTC.
pub(super) fn utc_ns(
    (year, month, day): (i64, u8, u8),
    (hour, minute, second): (u8, u8, u8),
    ahead: i64,
) -> Option<i64> {
    let is_date = (1..=12).contains(&month) && (1..=31).contains(&day);
    if !is_date || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Years that start in March have their extra day at the end.
    let (year, month) = match i64::from(month) {
        month @ 3.. => (year, month - 3),
        month => (year - 1, month + 9),
    };
    let leap_days = year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    let days = year * 365 + leap_days + (month * 153 + 2) / 5 + i64::from(day) - 1 - 719_468;
    let minutes = days * 1440 + i64::from(hour) * 60 + i64::from(minute) - ahead;
    (minutes * 60 + i64::from(second)).checked_mul(1_000_000_000)
}

/// Whether the image has Rock Ridge, and how much to skip in each record.
fn unix_skip(parts: &mut Parts, volume: &Volume) -> io::Result<Option<usize>> {
    let mut record = [0; 255];
    let at = parts.seek(SeekFrom::Start(u64::from(volume.root.at) * volume.block))?;
    let len = parts.read_at(&mut record, at)?;
    let extra = Record::parse(&record[..len]).map(|record| record.extra).unwrap_or_default();
    // Some programs put their own data before it.
    let mark = [0, 14].iter().find_map(|&at| extra.get(at..)?.first_chunk::<7>());
    Ok(mark.and_then(|mark| match mark {
        [b'S', b'P', 7, _, 0xbe, 0xef, skip] => Some((*skip).into()),
        _ => None,
    }))
}

#[derive(Clone, Copy)]
enum Names {
    Short,
    Joliet,
    Unix { skip: usize },
}

struct Walk<'a> {
    parts: &'a mut Parts,
    found: &'a mut Found,
    block: u64,
    names: Names,
}

/// A folder whose list is still to be read.
struct Folder {
    path: String,
    list: Extent,
}

impl Walk<'_> {
    fn all(mut self, root: Record, progress: &dyn Progress) -> Result<()> {
        let list = self.extent(&root);
        self.found.is_new_folder(u64::from(root.at) * self.block);
        let mut left = vec![Folder { path: String::new(), list }];
        while let Some(folder) = left.pop() {
            go_on(progress)?;
            match self.folder(&folder, &mut left) {
                // The others may still be good.
                Err(Error::Damaged(_)) if !folder.path.is_empty() => {
                    self.found.list.leave_out(&folder.path, CUT)?;
                }
                result => result?,
            }
        }
        Ok(())
    }

    fn extent(&self, record: &Record) -> Extent {
        Extent { at: Some(u64::from(record.at) * self.block), len: record.len.into() }
    }

    fn folder(&mut self, folder: &Folder, left: &mut Vec<Folder>) -> Result<()> {
        // A file in several places, as far as it was read.
        let mut before: Option<(Record, Vec<Extent>)> = None;
        let mut at = folder.list.at.unwrap_or(0);
        let end = at + folder.list.len;
        while at < end {
            // No record goes over the end of a sector.
            let mut sector = [0; SECTOR as usize];
            let len = (end - at).min(SECTOR) as usize;
            self.found.take_room(len as u64)?;
            self.parts.seek(SeekFrom::Start(at)).map_err(problem)?;
            self.parts.read_exact(&mut sector[..len]).map_err(problem)?;
            at += len as u64;
            let mut rest = &sector[..len];
            while let Some(&len @ 1..) = rest.first() {
                let record = Record::parse(rest).ok_or_else(|| Error::damaged(CUT))?;
                rest = &rest[usize::from(len)..];
                if record.is_own() || record.flags & Record::ASSOCIATED != 0 {
                    continue;
                }
                let (extent, goes_on) = (self.extent(&record), record.flags & Record::GOES_ON != 0);
                let (first, mut extents) = before.take().unwrap_or((record, Vec::new()));
                extents.push(extent);
                match goes_on {
                    true => before = Some((first, extents)),
                    false => self.item(&folder.path, first, extents, left)?,
                }
            }
        }
        if before.is_some() { Err(Error::damaged(CUT)) } else { Ok(()) }
    }

    fn item(
        &mut self,
        folder: &str,
        record: Record,
        extents: Vec<Extent>,
        left: &mut Vec<Folder>,
    ) -> Result<()> {
        let unix = match self.names {
            Names::Unix { skip } => self.unix(record.extra.get(skip..).unwrap_or_default())?,
            _ => Unix::default(),
        };
        if unix.is_moved {
            return Ok(());
        }
        let name = match (self.names, unix.name) {
            (Names::Joliet, _) => {
                let (letters, _) = record.name.as_chunks();
                let letters: Vec<_> = letters.iter().map(|&two| u16::from_be_bytes(two)).collect();
                without_version(&String::from_utf16_lossy(&letters)).to_owned()
            }
            (_, Some(name)) => text(name),
            _ => {
                let name = text(record.name);
                let name = without_version(&name);
                name.strip_suffix('.').unwrap_or(name).to_owned()
            }
        };
        let Some(path) = join(folder, &name) else {
            return self.found.list.leave_out(&(folder.to_owned() + "/?"), NO_NAME);
        };
        let mut entry = Entry {
            path,
            kind: EntryKind::Dir,
            modified_ns: unix.modified_ns.unwrap_or(record.modified_ns),
            readonly: false,
            hidden: !matches!(self.names, Names::Unix { .. }) && record.flags & Record::HIDDEN != 0,
        };
        let list = match unix.moved_to {
            Some(block) => Some(self.moved(block)?),
            None => (record.flags & Record::FOLDER != 0).then(|| extents[0]),
        };
        if let Some(list) = list {
            let folder = Folder { path: entry.path.clone(), list };
            if self.found.folder(entry, list.at.unwrap_or(0))? {
                left.push(folder);
            }
            return Ok(());
        }
        match unix.mode & 0o170_000 {
            0o120_000 => {
                entry.kind = EntryKind::Link { target: text(unix.target), is_dir: false };
                self.found.list.add(entry)?;
                Ok(())
            }
            0o010_000 | 0o020_000 | 0o060_000 | 0o140_000 => {
                self.found.list.leave_out(&entry.path, NOT_ON_WINDOWS)
            }
            _ if unix.is_packed || record.has_gaps => {
                self.found.list.leave_out(&entry.path, NOT_READABLE_YET)
            }
            _ => {
                let size = extents.iter().map(|extent| extent.len).sum();
                self.found.file(entry, size, extents)
            }
        }
    }

    /// The list of a folder that was too deep for ISO 9660 and is somewhere else.
    fn moved(&mut self, block: u32) -> Result<Extent> {
        let at = u64::from(block) * self.block;
        let mut record = [0; 255];
        let len = self.parts.read_at(&mut record, at).map_err(problem)?;
        let own = Record::parse(&record[..len]).ok_or_else(|| Error::damaged(CUT))?;
        Ok(Extent { at: Some(at), len: own.len.into() })
    }

    /// Reads the fields of Rock Ridge.
    fn unix(&mut self, extra: &[u8]) -> Result<Unix> {
        const MOST_PLACES: usize = 40;
        let mut unix = Unix::default();
        let mut fields = extra.to_vec();
        for _ in 0..MOST_PLACES {
            let Some((block, offset, len)) = unix.read(&fields) else { return Ok(unix) };
            self.found.take_room(len.into())?;
            let at = u64::from(block) * self.block + u64::from(offset);
            fields = vec![0; len.min(SECTOR as u32) as usize];
            self.parts.seek(SeekFrom::Start(at)).map_err(problem)?;
            self.parts.read_exact(&mut fields).map_err(problem)?;
        }
        Err(Error::damaged(CUT))
    }
}

/// What Rock Ridge says about a file.
#[derive(Default)]
struct Unix {
    name: Option<Vec<u8>>,
    /// Zero if there is none.
    mode: u32,
    /// Where a link leads to.
    target: Vec<u8>,
    /// The last part of the target isn't complete yet.
    is_open: bool,
    modified_ns: Option<i64>,
    /// The block of the folder that belongs here.
    moved_to: Option<u32>,
    /// This folder belongs somewhere else, where the field above leads to it.
    is_moved: bool,
    /// Compressed, or without its zeros.
    is_packed: bool,
}

impl Unix {
    /// Returns the block, the place in it and the length of more fields.
    fn read(&mut self, mut fields: &[u8]) -> Option<(u32, u32, u32)> {
        let mut more = None;
        while let &[a, b, len, _, ..] = fields
            && len >= 4
        {
            let Some((field, after)) = fields.split_at_checked(len.into()) else { break };
            let data = &field[4..];
            let number = |at: usize| Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?));
            match (&[a, b], data) {
                (b"ST", _) => break,
                // Every number is there twice, in both orders of bytes.
                (b"CE", _) => more = number(0).zip(number(8)).zip(number(16)),
                (b"PX", _) => self.mode = number(0).unwrap_or(0),
                (b"CL", _) => self.moved_to = number(0),
                (b"RE", _) => self.is_moved = true,
                (b"ZF" | b"SF", _) => self.is_packed = true,
                // 2 and 4 stand for the folder itself and the one it is in.
                (b"NM", [flags, name @ ..]) if flags & 6 == 0 => {
                    self.name.get_or_insert_default().extend(name);
                }
                (b"SL", [_, target @ ..]) => self.add_target(target),
                (b"TF", [flags, dates @ ..]) => {
                    self.modified_ns = modified(*flags, dates).or(self.modified_ns);
                }
                _ => {}
            }
            fields = after;
        }
        more.map(|((block, offset), len)| (block, offset, len))
    }

    fn add_target(&mut self, mut parts: &[u8]) {
        while let [flags, len, rest @ ..] = parts {
            let Some((name, after)) = rest.split_at_checked((*len).into()) else { break };
            if !self.is_open && !matches!(self.target.last(), None | Some(b'/')) {
                self.target.push(b'/');
            }
            self.target.extend(match flags & 0xe {
                2 => &b"."[..],
                4 => b"..",
                8 => b"/",
                _ => name,
            });
            self.is_open = flags & 1 != 0;
            parts = after;
        }
    }
}

/// The second one of up to seven dates, of which `flags` says which ones there are.
fn modified(flags: u8, dates: &[u8]) -> Option<i64> {
    let skip = usize::from(flags & 1);
    if flags & 2 == 0 {
        return None;
    }
    if flags & 0x80 == 0 {
        let date = short_date(dates.get(7 * skip..)?.get(..7)?);
        return Some(date).filter(|&date| date != NO_DATE);
    }
    // 16 digits up to hundredths of a second, and the time zone.
    let date = dates.get(17 * skip..)?.get(..17)?;
    let number = |from: usize, to: usize| str::from_utf8(&date[from..to]).ok()?.parse::<u16>().ok();
    let small = |from: usize| number(from, from + 2).map(|number| number as u8);
    let day = (number(0, 4)?.into(), small(4)?, small(6)?);
    utc_ns(day, (small(8)?, small(10)?, small(12)?), 15 * i64::from(date[16] as i8))
}

fn text(name: Vec<u8>) -> String {
    String::from_utf8(name).unwrap_or_else(|e| winfs::from_oem(e.as_bytes()))
}

/// Without the `;1` at the end.
fn without_version(name: &str) -> &str {
    match name.rsplit_once(';') {
        Some((name, version)) if version.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => name,
    }
}

/// `None` if this can't be the name of one file.
pub(super) fn join(folder: &str, name: &str) -> Option<String> {
    match name {
        "" | "." => None,
        name if name.contains('/') => None,
        name if folder.is_empty() => Some(name.to_owned()),
        name => Some(format!("{folder}/{name}")),
    }
}

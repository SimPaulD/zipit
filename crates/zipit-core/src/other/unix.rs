//! `.cpio`, and the packages of Linux systems.
//!
//! A `.deb` has a `.tar` with its files, and an `.rpm` a compressed `.cpio`. Only those are
//! shown, not what is for the package manager.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

use super::parts::Parts;
use super::tar::{Decompressed, decompressed, open_as, text};
use super::{
    CUT, Kind, LONGEST_PATH, List, NOT_ON_WINDOWS, Opened, Password, Reader, Run, fill,
    memory_limit, problem, tidy,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on};

const MORE: &str = "something else follows its files, which zipit can't read";

pub(crate) fn open_deb(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    const START: u64 = 8;
    const HEADER: usize = 60;
    let mut at = START;
    loop {
        let mut header = [0; HEADER];
        parts.seek(SeekFrom::Start(at)).map_err(problem)?;
        if fill(&mut parts, &mut header).map_err(problem)? < HEADER {
            return Err(Error::damaged(CUT));
        }
        let field = |from, to| str::from_utf8(&header[from..to]).unwrap_or_default().trim_end();
        let size = field(48, 58).parse().map_err(|_| Error::damaged(CUT))?;
        at += HEADER as u64;
        if let Some(ending) = field(0, 16).trim_end_matches('/').strip_prefix("data.tar") {
            let mut data = parts.section(at, size);
            let kind = match ending {
                "" => Kind::Tar,
                ".lzma" => Kind::Lzma,
                _ => compression(&mut data)?.ok_or_else(|| unknown("a .deb"))?,
            };
            return open_as(data, kind, true, progress);
        }
        at = size.checked_next_multiple_of(2).and_then(|size| at.checked_add(size)).ok_or_else(
            // More than any file can have.
            || Error::damaged(CUT),
        )?;
    }
}

pub(crate) fn open_rpm(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    const START: u64 = 96;
    let mut at = START;
    for is_last in [false, true] {
        let mut header = [0; 16];
        parts.seek(SeekFrom::Start(at)).map_err(problem)?;
        parts.read_exact(&mut header).map_err(problem)?;
        let [0x8e, 0xad, 0xe8, _, _, _, _, _, a, b, c, d, e, f, g, h] = header else {
            return Err(Error::damaged(CUT));
        };
        let (lines, len) = (u32::from_be_bytes([a, b, c, d]), u32::from_be_bytes([e, f, g, h]));
        at += 16 + 16 * u64::from(lines) + u64::from(len);
        if !is_last {
            at = at.next_multiple_of(8);
        }
    }
    let mut data = parts.section(at, u64::MAX);
    let kind = compression(&mut data)?.ok_or_else(|| unknown("an .rpm"))?;
    open_cpio(data, Some(kind).filter(|&kind| kind != Kind::Cpio), progress)
}

fn unknown(what: &str) -> Error {
    Error::NotSupported(format!("{what} with this compression"))
}

fn compression(data: &mut Parts) -> Result<Option<Kind>> {
    let mut start = [0; 3];
    data.read_at(&mut start, 0).map_err(problem)?;
    let kind = match start {
        // The usual start of this method, which has no mark.
        [0x5d, 0, 0] => Some(Kind::Lzma),
        _ => Kind::of_parts(data).map_err(problem)?,
    };
    let is_known = |kind: &Kind| {
        matches!(kind, Kind::Gz | Kind::Bz2 | Kind::Xz | Kind::Zst | Kind::Lzma | Kind::Cpio)
    };
    Ok(kind.filter(is_known))
}

/// The oldest form has only two bytes as its mark, so its other parts have to make sense too.
pub(crate) fn is_cpio(start: &[u8]) -> bool {
    if let [b'0', b'7', b'0', b'7', b'0', b'1' | b'2' | b'7', ..] = start {
        return true;
    }
    let Some(numbers) = start.first_chunk().and_then(old_numbers) else { return false };
    let name_len = usize::from(numbers[10]);
    // The name ends with a zero, if there is that much here.
    let end = start.get(OLD_HEADER + name_len.saturating_sub(1));
    name_len > 1 && FileType::of(numbers[3].into()).is_some() && end.is_none_or(|&byte| byte == 0)
}

const OLD_HEADER: usize = 26;

fn has_old_mark(start: &[u8]) -> bool {
    let mut header = [0; OLD_HEADER];
    header.iter_mut().zip(start).for_each(|(to, from)| *to = *from);
    old_numbers(&header).is_some()
}

/// The numbers in a header of the oldest form. Which byte of them is first shows in the mark.
fn old_numbers(header: &[u8; OLD_HEADER]) -> Option<[u16; 13]> {
    const MARK: u16 = 0o070_707;
    let is_big = match u16::from_le_bytes([header[0], header[1]]) {
        MARK => false,
        mark if mark.swap_bytes() == MARK => true,
        _ => return None,
    };
    let number = |i: usize| {
        let number = u16::from_le_bytes([header[2 * i], header[2 * i + 1]]);
        if is_big { number.swap_bytes() } else { number }
    };
    Some(std::array::from_fn(number))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileType {
    File,
    Folder,
    Link,
    /// Something that only Unix has.
    Other,
}

impl FileType {
    fn of(mode: u32) -> Option<Self> {
        Some(match mode >> 12 & 15 {
            0o10 => Self::File,
            0o04 => Self::Folder,
            0o12 => Self::Link,
            0o01 | 0o02 | 0o06 | 0o11 | 0o14 => Self::Other,
            _ => return None,
        })
    }
}

/// Where a `.cpio` comes from. It has no list, so it is read from start to end.
enum Source<'a> {
    File(Parts),
    Compressed(BufReader<Decompressed<'a>>),
}

impl Source<'_> {
    /// Goes to the next byte that isn't zero. `false` if there is none.
    fn skip_zeros(&mut self) -> io::Result<bool> {
        loop {
            let (zeros, len) = match self {
                Self::File(parts) => {
                    let at = parts.stream_position()?;
                    let mut data = Vec::new();
                    parts.by_ref().take(64 << 10).read_to_end(&mut data)?;
                    let zeros = data.iter().take_while(|&&byte| byte == 0).count();
                    parts.seek(SeekFrom::Start(at + zeros as u64))?;
                    (zeros, data.len())
                }
                Self::Compressed(source) => {
                    let data = source.fill_buf()?;
                    let zeros = data.iter().take_while(|&&byte| byte == 0).count();
                    let len = data.len();
                    source.consume(zeros);
                    (zeros, len)
                }
            };
            if zeros < len || len == 0 {
                return Ok(len > 0);
            }
        }
    }

    fn skip(&mut self, count: u64) -> io::Result<()> {
        let skipped = match self {
            Self::File(parts) => {
                let at = parts.stream_position()?;
                let end = at.saturating_add(count).min(parts.len());
                parts.seek(SeekFrom::Start(end))? - at
            }
            Self::Compressed(data) => io::copy(&mut data.take(count), &mut io::sink())?,
        };
        if skipped < count { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(()) }
    }
}

impl Read for Source<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(parts) => parts.read(buffer),
            Self::Compressed(data) => data.read(buffer),
        }
    }
}

struct Header {
    name: Vec<u8>,
    kind: Option<FileType>,
    /// Which of several archives, one behind the other, it is in.
    archive: u32,
    /// The device and the number that all names of the same file share.
    id: (u64, u64),
    links: u32,
    modified: u32,
    size: u64,
    /// What follows the data.
    padding: u64,
}

struct Items<'a> {
    source: Source<'a>,
    /// What is left of the item before.
    left: u64,
    /// Which archive is being read, and how many have ended.
    archive: u32,
    ended: u32,
    /// Whether something that is no `.cpio` follows them.
    more: bool,
}

impl Items<'_> {
    /// `None` is the end.
    fn next(&mut self) -> io::Result<Option<Header>> {
        const END: &[u8] = b"TRAILER!!!";
        while let Some(header) = self.next_of_any()? {
            if header.name != END {
                return Ok(Some(header));
            }
            self.ended += 1;
            let left = std::mem::take(&mut self.left);
            self.source.skip(left)?;
        }
        Ok(None)
    }

    fn next_of_any(&mut self) -> io::Result<Option<Header>> {
        const LONGEST_NAME: u64 = 64 << 10;
        let left = std::mem::take(&mut self.left);
        self.source.skip(left)?;
        // Between two archives, and behind the last one.
        let is_first = self.ended != self.archive;
        if is_first && !self.source.skip_zeros()? {
            return Ok(None);
        }
        let mut mark = Vec::new();
        self.source.by_ref().take(6).read_to_end(&mut mark)?;
        let is_known = mark.starts_with(b"0707") || mark.len() == 6 && has_old_mark(&mark);
        if is_first && !is_known {
            self.more = true;
            return Ok(None);
        }
        self.archive = self.ended;
        let mark: [u8; 6] = mark.try_into().map_err(|_| io::ErrorKind::UnexpectedEof)?;
        // The size of the header, and to a multiple of what everything is padded.
        let (len, to, name_len, mut header) = match &mark {
            b"070701" | b"070702" => self.new_header()?,
            b"070707" => self.octal_header()?,
            b"07070X" => {
                let e = Error::NotSupported("an .rpm with files above 4 GB".into());
                return Err(io::Error::other(e));
            }
            _ => self.old_header(mark)?,
        };
        if name_len == 0 || name_len > LONGEST_NAME {
            return Err(io::Error::other("a name in it makes no sense"));
        }
        header.name = vec![0; name_len as usize];
        self.source.read_exact(&mut header.name)?;
        let end = header.name.iter().position(|&byte| byte == 0).unwrap_or(header.name.len());
        header.name.truncate(end);
        let padding = |len: u64| (to - len % to) % to;
        self.source.skip(padding(len + name_len))?;
        header.padding = padding(header.size);
        header.archive = self.archive;
        self.left = header.size + header.padding;
        Ok(Some(header))
    }

    fn new_header(&mut self) -> io::Result<(u64, u64, u64, Header)> {
        let numbers = self.numbers::<13>([8; 13], 16)?;
        let [inode, mode, _, _, links, modified, size, major, minor, _, _, name_len, _] = numbers;
        let id = (major << 32 | minor, inode);
        Ok((110, 4, name_len, header(mode, id, links, modified, size)))
    }

    fn octal_header(&mut self) -> io::Result<(u64, u64, u64, Header)> {
        let numbers = self.numbers([6, 6, 6, 6, 6, 6, 6, 11, 6, 11], 8)?;
        let [device, inode, mode, _, _, links, _, modified, name_len, size] = numbers;
        Ok((76, 1, name_len, header(mode, (device, inode), links, modified, size)))
    }

    fn old_header(&mut self, start: [u8; 6]) -> io::Result<(u64, u64, u64, Header)> {
        let mut bytes = [0; OLD_HEADER];
        bytes[..6].copy_from_slice(&start);
        self.source.read_exact(&mut bytes[6..])?;
        let numbers = old_numbers(&bytes);
        let numbers = numbers.ok_or_else(|| io::Error::other("a header is damaged"))?;
        let [_, device, inode, mode, _, _, links, _, high, low, name_len, size_high, size_low] =
            numbers.map(u64::from);
        let (modified, size) = (high << 16 | low, size_high << 16 | size_low);
        Ok((26, 2, name_len, header(mode, (device, inode), links, modified, size)))
    }

    /// Numbers that are written as text of these lengths.
    fn numbers<const N: usize>(&mut self, lens: [usize; N], base: u32) -> io::Result<[u64; N]> {
        let mut numbers = [0; N];
        for (number, len) in numbers.iter_mut().zip(lens) {
            let mut digits = [0; 11];
            self.source.read_exact(&mut digits[..len])?;
            let text = str::from_utf8(&digits[..len]).ok();
            let value = text.and_then(|text| u64::from_str_radix(text, base).ok());
            *number = value.ok_or_else(|| io::Error::other("a header is damaged"))?;
        }
        Ok(numbers)
    }
}

/// All numbers are below 2^33.
fn header(mode: u64, id: (u64, u64), links: u64, modified: u64, size: u64) -> Header {
    Header {
        name: Vec::new(),
        kind: FileType::of(mode as u32),
        archive: 0,
        id,
        links: links as u32,
        modified: modified as u32,
        size,
        padding: 0,
    }
}

struct CpioReader {
    parts: Parts,
    /// How it is compressed.
    kind: Option<Kind>,
    /// Sorted: the number of an item, and an entry that gets its data. Files with several
    /// names have several entries.
    files: Vec<(usize, usize)>,
}

impl CpioReader {
    fn items<'a>(
        &self,
        memory: u64,
        progress: &'a dyn Progress,
        counts: bool,
    ) -> Result<Items<'a>> {
        let source = match self.kind {
            None => Source::File(self.parts.clone()),
            Some(kind) => {
                let data = decompressed(&self.parts, kind, memory, progress, counts)?;
                Source::Compressed(BufReader::new(data))
            }
        };
        Ok(Items { source, left: 0, ended: 0, archive: 0, more: false })
    }
}

pub(crate) fn open_cpio(
    parts: Parts,
    kind: Option<Kind>,
    progress: &dyn Progress,
) -> Result<Opened> {
    /// The other names of a file: where its data is and how long, and who still waits for it.
    #[derive(Default)]
    struct Same {
        data: Option<(usize, u64)>,
        waiting: Vec<usize>,
    }
    let mut reader = CpioReader { parts, kind, files: Vec::new() };
    let mut items = reader.items(memory_limit(), progress, true)?;
    let mut list = List::new();
    let mut same: HashMap<(u32, (u64, u64)), Same> = HashMap::new();
    for number in 0.. {
        go_on(progress)?;
        let header = match items.next().map_err(problem) {
            Ok(Some(header)) => header,
            Ok(None) => break,
            // What came before may be fine.
            Err(Error::Damaged(_)) if number > 0 => {
                list.leave_out(reader.parts.name(), CUT)?;
                break;
            }
            Err(e) => return Err(e),
        };
        let path = tidy(&text(&header.name));
        if path.is_empty() {
            continue;
        }
        let mut size = header.size;
        let kind = match header.kind {
            Some(FileType::File) => EntryKind::File { size, runs: Vec::new() },
            Some(FileType::Folder) => EntryKind::Dir,
            Some(FileType::Link) if size <= LONGEST_PATH => {
                let mut target = vec![0; size as usize];
                if let Err(e) = items.source.read_exact(&mut target).map_err(problem) {
                    match e {
                        Error::Damaged(_) => list.leave_out(reader.parts.name(), CUT)?,
                        e => return Err(e),
                    }
                    break;
                }
                items.left = header.padding;
                EntryKind::Link { target: text(&target), is_dir: false }
            }
            _ => {
                list.leave_out(&path, NOT_ON_WINDOWS)?;
                continue;
            }
        };
        let is_file = matches!(kind, EntryKind::File { .. });
        let modified_ns = i64::from(header.modified) * 1_000_000_000;
        let entry = Entry { path, kind, modified_ns, readonly: false, hidden: false };
        let entry = list.add(entry)?;
        if !is_file {
            continue;
        }
        let mut source = number;
        if header.links > 1 {
            // Only one of the names has the data, often the last one.
            let same = same.entry((header.archive, header.id)).or_default();
            if size > 0 {
                same.data = Some((number, size));
                for waiting in same.waiting.drain(..) {
                    set_size(&mut list, waiting, size);
                    reader.files.push((number, waiting));
                }
            } else if let Some(data) = same.data {
                (source, size) = data;
                set_size(&mut list, entry, size);
            } else {
                same.waiting.push(entry);
                continue;
            }
        }
        reader.files.push((source, entry));
    }
    if items.more {
        list.leave_out(reader.parts.name(), MORE)?;
    }
    drop(items);
    // They are empty.
    for entry in same.into_values().flat_map(|same| same.waiting) {
        reader.files.push((usize::MAX, entry));
    }
    reader.files.sort_unstable();
    list.find_link_types();
    let (entries, left_out) = (list.entries, list.left_out);
    Ok(Opened { size: None, entries, left_out, locked: false, reader: Box::new(reader) })
}

fn set_size(list: &mut List, entry: usize, size: u64) {
    if let Some(entry) = list.entries.get_mut(entry) {
        entry.kind = EntryKind::File { size, runs: Vec::new() };
    }
}

impl Reader for CpioReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let mut wanted = wanted.to_vec();
        wanted.sort_unstable();
        let files = self.files.iter().filter(|(_, entry)| wanted.binary_search(entry).is_ok());
        let (files, empty): (Vec<_>, Vec<_>) = files.partition(|(number, _)| *number < usize::MAX);
        for &(_, entry) in empty {
            run.deliver(&[entry], &mut io::empty())?;
        }
        let mut items = self.items(run.memory_limit, run.progress, false)?;
        let mut number = 0;
        for group in files.chunk_by(|a, b| a.0 == b.0) {
            let header = loop {
                go_on(run.progress)?;
                let header = items.next().map_err(problem)?.ok_or_else(|| Error::damaged(CUT))?;
                number += 1;
                if number > group[0].0 {
                    break header;
                }
            };
            let entries: Vec<_> = group.iter().map(|(_, entry)| *entry).collect();
            let mut data = items.source.by_ref().take(header.size);
            run.deliver(&entries, &mut data)?;
            items.left = data.limit() + header.padding;
        }
        Ok(())
    }
}

//! `.arj`, from the time of MS-DOS.

use std::io::{self, Read, Seek, SeekFrom};

use delharc::CompressionMethod;
use delharc::decode::{Decoder, DecoderAny};

use super::parts::Parts;
use super::tar::text;
use super::{
    CUT, List, NO_DATE, NOT_READABLE_YET, Opened, Password, Reader, Run, dos_date, in_parallel,
    problem, tidy,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on, winfs};

const IS_LOCKED: u8 = 1;
const GOES_ON: u8 = 4;
const STARTED_BEFORE: u8 = 8;
const HAS_SLASHES: u8 = 0x10;

struct File {
    entry: usize,
    at: u64,
    packed: u64,
    size: u64,
    method: u8,
    sum: u32,
}

struct ArjReader {
    parts: Parts,
    /// In the order of the entries.
    files: Vec<File>,
}

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    // About the archive itself.
    read_header(&mut parts).map_err(problem)?;
    let mut list = List::new();
    let mut files = Vec::new();
    loop {
        go_on(progress)?;
        let header = match read_header(&mut parts).map_err(problem) {
            Ok(Some(header)) => header,
            Ok(None) => break,
            // What came before may be fine.
            Err(Error::Damaged(_)) => {
                list.leave_out(parts.name(), CUT)?;
                break;
            }
            Err(e) => return Err(e),
        };
        let at = parts.stream_position().map_err(problem)?;
        let end = at + u64::from(header.packed);
        parts.seek(SeekFrom::Start(end)).map_err(problem)?;
        let path = tidy(&header.name);
        let kind = match header.kind {
            _ if path.is_empty() => continue,
            FOLDER => EntryKind::Dir,
            0 | 1 => EntryKind::File { size: header.size.into(), runs: Vec::new() },
            // The name of a disk, and other things that aren't files.
            _ => continue,
        };
        if header.kind != FOLDER {
            let reason = match header.flags {
                flags if flags & (GOES_ON | STARTED_BEFORE) != 0 => "it goes on in another file",
                flags if flags & IS_LOCKED != 0 => "zipit can't read password-protected .arj files",
                _ if header.method > 4 => NOT_READABLE_YET,
                _ => "",
            };
            if !reason.is_empty() {
                list.leave_out(&path, reason)?;
                continue;
            }
        }
        let attributes = if header.is_dos { header.attributes.into() } else { 0 };
        let entry = list.add(Entry {
            path,
            kind,
            modified_ns: header.modified,
            readonly: attributes & winfs::READONLY != 0,
            hidden: attributes & winfs::HIDDEN != 0,
        })?;
        if header.kind != FOLDER {
            let (packed, size) = (header.packed.into(), header.size.into());
            files.push(File { entry, at, packed, size, method: header.method, sum: header.sum });
        }
    }
    let (entries, left_out) = (list.entries, list.left_out);
    let reader = Box::new(ArjReader { parts, files });
    Ok(Opened { size: None, entries, left_out, locked: false, reader })
}

const FOLDER: u8 = 3;

struct Header {
    name: String,
    /// Whether the attributes are those of MS-DOS and Windows.
    is_dos: bool,
    flags: u8,
    method: u8,
    kind: u8,
    modified: i64,
    packed: u32,
    size: u32,
    sum: u32,
    attributes: u16,
}

/// `None` is the end.
fn read_header(parts: &mut Parts) -> io::Result<Option<Header>> {
    const SHORTEST: usize = 30;
    const LONGEST: usize = 2600;
    let damaged = || io::Error::other("a header is damaged");
    let mut start = [0; 4];
    parts.read_exact(&mut start)?;
    let [0x60, 0xea, low, high] = start else { return Err(damaged()) };
    let len = u16::from_le_bytes([low, high]).into();
    if len == 0 {
        return Ok(None);
    }
    if !(SHORTEST..=LONGEST).contains(&len) {
        return Err(damaged());
    }
    let header = checked(parts, len)?;
    // Others may follow, which nobody uses.
    loop {
        let mut len = [0; 2];
        parts.read_exact(&mut len)?;
        match u16::from_le_bytes(len) {
            0 => break,
            len => drop(checked(parts, len.into())?),
        }
    }
    let number = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let name = header.get(header[0].into()..).ok_or_else(damaged)?;
    let name = text(name.split(|&byte| byte == 0).next().unwrap_or_default());
    let has_slashes = header[4] & HAS_SLASHES != 0;
    let date = number(8);
    Ok(Some(Header {
        name: if has_slashes { name } else { name.replace('\\', "/") },
        // Also OS/2, and two versions of Windows.
        is_dos: matches!(header[3], 0 | 5 | 10 | 11),
        flags: header[4],
        method: header[5],
        kind: header[6],
        modified: if date == 0 { NO_DATE } else { dos_date((date >> 16) as u16, date as u16) },
        packed: number(12),
        size: number(16),
        sum: number(20),
        attributes: number(24).to_le_bytes()[2..]
            .iter()
            .rev()
            .fold(0, |n, &b| n << 8 | u16::from(b)),
    }))
}

/// Reads something that has its checksum behind it.
fn checked(parts: &mut Parts, len: usize) -> io::Result<Vec<u8>> {
    let (mut data, mut sum) = (vec![0; len], [0; 4]);
    parts.read_exact(&mut data)?;
    parts.read_exact(&mut sum)?;
    if crc32fast::hash(&data) != u32::from_le_bytes(sum) {
        return Err(io::Error::other("a header is damaged"));
    }
    Ok(data)
}

impl Reader for ArjReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let files = wanted.iter().filter_map(|&entry| {
            let at = self.files.binary_search_by_key(&entry, |file| file.entry).ok()?;
            self.files.get(at)
        });
        let files: Vec<_> = files.collect();
        in_parallel(
            run.threads.min(files.len()),
            &files,
            || (),
            |(), file| {
                let data = self.parts.section(file.at, file.packed);
                let method = match file.method {
                    0 => Method::Stored(data),
                    4 => Method::Fastest(Box::new(Fastest::new(data))),
                    // The first three only differ in how much time the packer took.
                    _ => {
                        let decoder =
                            DecoderAny::new_from_compression(CompressionMethod::Lh6, data);
                        Method::Lzh(Box::new(decoder))
                    }
                };
                let sum = crc32fast::Hasher::new();
                run.deliver(&[file.entry], &mut Content { method, left: file.size, sum, file })
            },
        )
    }
}

enum Method {
    Stored(Parts),
    Lzh(Box<DecoderAny<Parts>>),
    Fastest(Box<Fastest>),
}

struct Content<'a> {
    method: Method,
    left: u64,
    sum: crc32fast::Hasher,
    file: &'a File,
}

impl Read for Content<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = self.left.min(buffer.len() as u64) as usize;
        let piece = &mut buffer[..len];
        if len == 0 {
            let is_right = self.left > 0 || self.sum.clone().finalize() == self.file.sum;
            return if is_right { Ok(0) } else { Err(io::Error::other("its checksum is wrong")) };
        }
        match &mut self.method {
            Method::Stored(data) => data.read_exact(piece)?,
            Method::Lzh(decoder) => decoder.fill_buffer(piece)?,
            Method::Fastest(decoder) => decoder.read_exact(piece)?,
        }
        self.sum.update(piece);
        self.left -= len as u64;
        Ok(len)
    }
}

/// Method 4: bytes, and copies of what came before, with codes that never change.
struct Fastest {
    data: Parts,
    /// Bits that were read but not used yet, and how many.
    bits: u32,
    count: u32,
    /// The end of what was decompressed so far, and how much of it was handed on.
    out: Vec<u8>,
    used: usize,
}

impl Fastest {
    /// Further back than any distance.
    const WINDOW: usize = 16 << 10;

    fn new(data: Parts) -> Self {
        Self { data, bits: 0, count: 0, out: Vec::new(), used: 0 }
    }

    /// Up to 13.
    fn read_bits(&mut self, count: u32) -> io::Result<u32> {
        while self.count < count {
            let mut byte = [0];
            self.data.read_exact(&mut byte)?;
            self.bits = self.bits << 8 | u32::from(byte[0]);
            self.count += 8;
        }
        self.count -= count;
        Ok(self.bits >> self.count & ((1 << count) - 1))
    }

    /// A number with `from` bits or more. Each 1 in front of it means one more.
    fn number(&mut self, from: u32, to: u32) -> io::Result<usize> {
        let (mut bits, mut start) = (from, 0);
        while bits < to && self.read_bits(1)? == 1 {
            start += 1 << bits;
            bits += 1;
        }
        Ok((start + self.read_bits(bits)?) as usize)
    }

    fn step(&mut self) -> io::Result<()> {
        let len = self.number(0, 7)?;
        if len == 0 {
            let byte = self.read_bits(8)? as u8;
            self.out.push(byte);
            return Ok(());
        }
        let distance = self.number(9, 13)? + 1;
        let from = self.out.len().checked_sub(distance);
        let from = from.ok_or_else(|| io::Error::other("its data makes no sense"))?;
        for i in from..from + len + 2 {
            self.out.push(self.out[i]);
        }
        Ok(())
    }
}

impl Read for Fastest {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.used == self.out.len() && !buffer.is_empty() {
            if self.out.len() > 4 * Self::WINDOW {
                self.out.drain(..self.out.len() - Self::WINDOW);
            }
            self.used = self.out.len();
            self.step()?;
        }
        let rest = &self.out[self.used..];
        let n = rest.len().min(buffer.len());
        buffer[..n].copy_from_slice(&rest[..n]);
        self.used += n;
        Ok(n)
    }
}

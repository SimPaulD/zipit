//! `.cab`, in which Windows and its drivers are delivered.

use std::io::{self, Read, Seek, SeekFrom};

use flate2::{Decompress, FlushDecompress};

use super::lzx::{FRAME, Lzx};
use super::parts::Parts;
use super::{List, NO_DATE, Opened, Password, Reader, Run, in_parallel, problem, tidy};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on, winfs};

/// Files are compressed together in "folders", which have nothing to do with those of names.
struct Folder {
    /// Where its first block is.
    at: u64,
    blocks: u16,
    method: u16,
}

struct File {
    entry: usize,
    folder: usize,
    /// Where it is in what comes out of the folder.
    start: u64,
    size: u64,
}

struct CabReader {
    parts: Parts,
    folders: Vec<Folder>,
    /// In the order of the entries.
    files: Vec<File>,
    /// How many bytes to skip in the header of each block.
    extra: u8,
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from(u16_at(bytes, at + 2)) << 16 | u32::from(u16_at(bytes, at))
}

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    const GOES_ON: u16 = 3;
    const HAS_EXTRA: u16 = 4;
    let mut header = [0; 36];
    parts.read_exact(&mut header).map_err(problem)?;
    let flags = u16_at(&header, 30);
    if flags & GOES_ON != 0 {
        return Err(Error::NotSupported("a .cab that is one of several".into()));
    }
    let (mut folder_extra, mut extra) = (0, 0);
    if flags & HAS_EXTRA != 0 {
        let mut lengths = [0; 4];
        parts.read_exact(&mut lengths).map_err(problem)?;
        (folder_extra, extra) = (lengths[2], lengths[3]);
        parts.seek(SeekFrom::Current(u16_at(&lengths, 0).into())).map_err(problem)?;
    }
    let mut folders = Vec::new();
    for _ in 0..u16_at(&header, 26) {
        let mut folder = [0; 8];
        parts.read_exact(&mut folder).map_err(problem)?;
        parts.seek(SeekFrom::Current(folder_extra.into())).map_err(problem)?;
        folders.push(Folder {
            at: u32_at(&folder, 0).into(),
            blocks: u16_at(&folder, 4),
            method: u16_at(&folder, 6),
        });
    }
    parts.seek(SeekFrom::Start(u32_at(&header, 16).into())).map_err(problem)?;
    let mut list = List::new();
    let mut files = Vec::new();
    for _ in 0..u16_at(&header, 28) {
        go_on(progress)?;
        let mut file = [0; 16];
        parts.read_exact(&mut file).map_err(problem)?;
        let mut name = Vec::new();
        loop {
            let mut byte = [0];
            parts.read_exact(&mut byte).map_err(problem)?;
            match byte {
                [0] => break,
                _ if name.len() == LONGEST_NAME => {
                    return Err(Error::damaged("a name has no end"));
                }
                _ => name.extend(byte),
            }
        }
        let attributes = u16_at(&file, 14);
        let size = u32_at(&file, 0).into();
        let entry = list.add(Entry {
            path: tidy(&text(name, attributes & IS_UTF8 != 0).replace('\\', "/")),
            kind: EntryKind::File { size, runs: Vec::new() },
            modified_ns: date(u16_at(&file, 10), u16_at(&file, 12)).unwrap_or(NO_DATE),
            readonly: u32::from(attributes) & winfs::READONLY != 0,
            hidden: u32::from(attributes) & winfs::HIDDEN != 0,
        })?;
        let folder = u16_at(&file, 8).into();
        files.push(File { entry, folder, start: u32_at(&file, 4).into(), size });
    }
    let reader = Box::new(CabReader { parts, folders, files, extra });
    Ok(Opened { size: None, entries: list.entries, left_out: list.left_out, locked: false, reader })
}

const LONGEST_NAME: usize = 1024;
const IS_UTF8: u16 = 0x80;

fn text(name: Vec<u8>, is_utf8: bool) -> String {
    match String::from_utf8(name) {
        Ok(name) if is_utf8 || name.is_ascii() => name,
        Ok(name) => winfs::from_ansi(name.as_bytes()),
        Err(e) => winfs::from_ansi(e.as_bytes()),
    }
}

/// As MS-DOS stored it, in the time zone of whoever made it.
fn date(date: u16, time: u16) -> Option<i64> {
    // Each is below 100.
    let bits = |from: u16, at: u32, count: u32| (from >> at & ((1 << count) - 1)) as u8;
    let day = (1980 + (date >> 9), bits(date, 5, 4), bits(date, 0, 5));
    winfs::local_to_utc_ns(day, (bits(time, 11, 5), bits(time, 5, 6), 2 * bits(time, 0, 5)))
}

impl Reader for CabReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let wanted = wanted.iter().filter_map(|&entry| {
            let at = self.files.binary_search_by_key(&entry, |file| file.entry).ok()?;
            self.files.get(at)
        });
        let mut wanted: Vec<_> = wanted.collect();
        wanted.sort_by_key(|file| (file.folder, file.start, file.size));
        let folders: Vec<_> = wanted.chunk_by(|a, b| a.folder == b.folder).collect();
        in_parallel(
            run.threads.min(folders.len()),
            &folders,
            || (),
            |(), files| self.folder(files, run),
        )
    }
}

impl CabReader {
    /// Reads a folder once, for these files in it.
    fn folder(&self, files: &[&File], run: &Run) -> Result<()> {
        let entries = |files: &[&File]| files.iter().map(|file| file.entry).collect::<Vec<_>>();
        let Some(folder) = files.first().and_then(|file| self.folders.get(file.folder)) else {
            return run.fail(&entries(files), "it goes on in another .cab");
        };
        let Some(method) = Method::new(folder.method) else {
            return run.fail(&entries(files), "it is compressed in a way zipit can't read");
        };
        let mut parts = self.parts.clone();
        parts.seek(SeekFrom::Start(folder.at)).map_err(problem)?;
        let extra = self.extra.into();
        let mut data =
            Blocks { parts, extra, left: folder.blocks, method, piece: vec![], used: 0, at: 0 };
        // Some have the same content.
        for same in files.chunk_by(|a, b| (a.start, a.size) == (b.start, b.size)) {
            let Some(skip) = same[0].start.checked_sub(data.at) else {
                run.fail(&entries(same), "its data is also a part of another file")?;
                continue;
            };
            let skipped = io::copy(&mut data.by_ref().take(skip), &mut Stop(run));
            match skipped {
                Err(e) => return run.damaged(&entries(files), e),
                Ok(_) => run.deliver(&entries(same), &mut data.by_ref().take(same[0].size))?,
            }
        }
        Ok(())
    }
}

/// Takes anything until the user cancels.
struct Stop<'a, 'b>(&'a Run<'b>);

impl io::Write for Stop<'_, '_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        go_on(self.0.progress).map_err(io::Error::other)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Method {
    Stored,
    Deflate(Box<Decompress>, Vec<u8>),
    Lzx(Box<Lzx>),
}

impl Method {
    fn new(method: u16) -> Option<Self> {
        match method & 15 {
            0 => Some(Self::Stored),
            1 => Some(Self::Deflate(Box::new(Decompress::new(false)), Vec::new())),
            3 => Lzx::new((method >> 8 & 31).into(), false).map(|lzx| Self::Lzx(Box::new(lzx))),
            // Quantum, which nobody has used for decades.
            _ => None,
        }
    }

    fn unpack(&mut self, data: Vec<u8>, size: usize) -> io::Result<Vec<u8>> {
        let wrong = || io::Error::other("a block makes no sense");
        match self {
            Self::Stored => Ok(data),
            Self::Lzx(lzx) => lzx.next(&data, size).map_err(|_| wrong()),
            Self::Deflate(inflate, before) => {
                let data = data.strip_prefix(b"CK").ok_or_else(wrong)?;
                inflate.reset(false);
                // Every block can refer to the one before.
                if !before.is_empty() {
                    inflate.set_dictionary(before).map_err(|_| wrong())?;
                }
                let mut out = Vec::with_capacity(size);
                inflate.decompress_vec(data, &mut out, FlushDecompress::Finish)?;
                before.clone_from(&out);
                Ok(out)
            }
        }
    }
}

/// What comes out of a folder.
struct Blocks {
    parts: Parts,
    extra: usize,
    left: u16,
    method: Method,
    piece: Vec<u8>,
    used: usize,
    /// How much was read so far.
    at: u64,
}

impl Blocks {
    fn load(&mut self) -> io::Result<()> {
        const HEADER: usize = 8;
        let mut header = vec![0; HEADER + self.extra];
        self.parts.read_exact(&mut header)?;
        let (packed, size) = (u16_at(&header, 4).into(), usize::from(u16_at(&header, 6)));
        let mut data = vec![0; packed];
        self.parts.read_exact(&mut data)?;
        let sum = u32_at(&header, 0);
        if sum != 0 && sum != checksum(&header[4..], checksum(&data, 0)) {
            return Err(io::Error::other("a checksum is wrong"));
        }
        self.piece = if size > FRAME { vec![] } else { self.method.unpack(data, size)? };
        if self.piece.len() != size {
            return Err(io::Error::other("a block has the wrong size"));
        }
        (self.used, self.left) = (0, self.left - 1);
        Ok(())
    }
}

impl Read for Blocks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.used == self.piece.len() {
            if self.left == 0 {
                return Ok(0);
            }
            if let Err(e) = self.load() {
                // Nothing after it can be read either.
                self.piece.clear();
                (self.used, self.left) = (0, 0);
                return Err(e);
            }
        }
        let rest = &self.piece[self.used..];
        let n = rest.len().min(buffer.len());
        buffer[..n].copy_from_slice(&rest[..n]);
        (self.used, self.at) = (self.used + n, self.at + n as u64);
        Ok(n)
    }
}

/// All groups of 4 bytes, combined.
fn checksum(data: &[u8], start: u32) -> u32 {
    let (groups, rest) = data.as_chunks();
    let sum = groups.iter().fold(start, |sum, &group| sum ^ u32::from_le_bytes(group));
    // The last ones are the other way round.
    sum ^ rest.iter().fold(0, |last, &byte| last << 8 | u32::from(byte))
}

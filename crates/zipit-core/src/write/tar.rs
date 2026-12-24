//! `.tar`, also compressed, and single compressed files.
//!
//! The tar, or the single file, is one long stream. It is cut into pieces that are
//! compressed on all cores, each on its own, so that the results can be joined: every
//! program reads them as one file.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};

use bzip2::write::BzEncoder;
use flate2::Crc;
use lzma_rust2::{CheckType, XzOptions, XzWriter};

use super::deflate::{self, WINDOW, deflate};
use super::pipeline::{self, Emit, Part, Stop};
use super::{PackKind, Target, Written, lzma_settings, read_all};
use crate::codec::{feed, shrinks, workers_for, zstd_compress};
use crate::other::{NO_END, problem};
use crate::scan::{ItemKind, Scan, ScanItem};
use crate::{Error, Mode, PackOptions, Progress, Result, Skipped};

pub(super) fn write(
    scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    write_after(0, &mut |_| Ok(()), scan, out, opts, progress)
}

/// Before the scanned files come those that `first` puts into the tar, with this many bytes.
/// Only the scanned ones are counted in the result.
pub(crate) fn write_after(
    first_bytes: u64,
    first: &mut dyn FnMut(&mut Stream) -> Result<()>,
    mut scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let how = How::new(opts);
    let total = first_bytes.saturating_add(scan.total_bytes);
    // A tar has names and dates of its own.
    let start = how.compression.start(if opts.kind.is_single() { &scan.items } else { &[] });
    out.write_all(&start)?;
    let mut at = Position { len: start.len() as u64, ..Default::default() };
    // Where the file began that is being written.
    let mut mark = at.clone();
    let written = Written::new(&mut scan);
    let is_single = opts.kind.is_single();
    let mut written = pipeline::run(
        (total, how.workers),
        progress,
        |emit, stop| {
            let mut stream = Stream::new(&how, emit, stop);
            if is_single {
                stream.single_file(scan.items, written)
            } else {
                first(&mut stream)?;
                stream.tar(scan.items, written)
            }
        },
        |job, part| {
            Ok(match job {
                Job::Piece { data, before } => {
                    let mut crc = Crc::new();
                    crc.update(&data[before..]);
                    let len = (data.len() - before) as u64;
                    Done::Piece { data: how.compress(data, before, part)?, crc, len }
                }
                Job::Mark => Done::Mark,
                Job::Forget => Done::Forget,
            })
        },
        |done, read| {
            match done {
                Done::Piece { data, crc, len } => {
                    out.write_all(&data)?;
                    at.len += data.len() as u64;
                    at.read += len;
                    at.add(&crc);
                    if how.compression == Compression::None {
                        at.hash.update(&data);
                    }
                }
                Done::Mark => mark = at.clone(),
                Done::Forget => {
                    at = mark.clone();
                    out.cut(at.len)?;
                }
            }
            progress.update(read.min(total), total, at.len);
            Ok(())
        },
    )?;
    if how.compression == Compression::Gz {
        let numbers = [at.crc.sum(), at.read as u32].map(u32::to_le_bytes);
        out.write_all(&[&deflate::END[..], &numbers.concat()].concat())?;
    }
    // Nothing in a plain tar tells whether it is damaged.
    written.hash = (how.compression == Compression::None).then(|| at.hash.finalize());
    Ok(written)
}

/// How much was written, and of what.
#[derive(Default)]
struct Position {
    len: u64,
    read: u64,
    crc: Crc,
    hash: blake3::Hasher,
}

impl Position {
    fn add(&mut self, crc: &Crc) {
        self.crc.combine(crc);
    }
}

impl Clone for Position {
    fn clone(&self) -> Self {
        let Self { len, read, crc, hash } = self;
        let mut copy = Self { len: *len, read: *read, crc: Crc::new(), hash: hash.clone() };
        copy.add(crc);
        copy
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    None,
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl Compression {
    fn start(self, items: &[ScanItem]) -> Vec<u8> {
        const DEFLATE: u8 = 8;
        const HAS_NAME: u8 = 8;
        const WINDOWS: u8 = 11;
        if self != Self::Gz {
            return Vec::new();
        }
        // The name and date of a single file. A tar has its own.
        let (name, date) = match items {
            [ScanItem { stored, kind: ItemKind::File { .. }, modified_ns, .. }] => {
                // The format has no place that says how other letters are stored.
                let name = Some(stored).filter(|name| name.is_ascii());
                (name, u32::try_from(modified_ns.div_euclid(BILLION)).unwrap_or(0))
            }
            _ => (None, 0),
        };
        let flags = if name.is_some() { HAS_NAME } else { 0 };
        let mut start = vec![0x1f, 0x8b, DEFLATE, flags];
        start.extend(date.to_le_bytes());
        start.extend([0, WINDOWS]);
        start.extend(name.into_iter().flat_map(|name| name.bytes().chain([0])));
        start
    }
}

/// The settings of a mode.
struct How {
    compression: Compression,
    mode: Mode,
    /// How many bytes are compressed at once.
    piece: usize,
    workers: usize,
}

impl How {
    fn new(opts: &PackOptions) -> Self {
        const MIB: u64 = 1 << 20;
        let compression = match opts.kind {
            PackKind::TarGz | PackKind::Gz => Compression::Gz,
            PackKind::TarBz2 | PackKind::Bz2 => Compression::Bz2,
            PackKind::TarXz | PackKind::Xz => Compression::Xz,
            PackKind::TarZst | PackKind::Zst => Compression::Zst,
            _ => Compression::None,
        };
        let (limit, threads) = (opts.memory_limit, opts.threads.max(1));
        let that_fit = |per_worker: u64| {
            usize::try_from(limit / per_worker).unwrap_or(usize::MAX).clamp(1, threads)
        };
        let (piece, workers) = match compression {
            Compression::None | Compression::Gz => (MIB, that_fit(8 * MIB)),
            Compression::Bz2 => (4 * MIB, that_fit(32 * MIB)),
            // Two pieces wait for each one that is being compressed.
            Compression::Zst => {
                let piece = opts.mode.block_size() as u64;
                (piece, workers_for(opts.mode, threads, limit.saturating_sub(4 * piece)))
            }
            Compression::Xz => {
                let (_, window, block) = lzma_settings(opts.mode);
                (block, that_fit(3 * block + 12 * u64::from(window)))
            }
        };
        Self { compression, mode: opts.mode, piece: piece as usize, workers }
    }

    fn compress(&self, data: Vec<u8>, before: usize, part: &Part) -> Result<Vec<u8>> {
        let failed = |e: io::Error| Error::Compression(e.to_string());
        let done = std::cell::Cell::new(0);
        let step = |n: u64| {
            done.set(done.get() + n);
            part.done(done.get(), data.len() as u64)
        };
        // Pictures and the like would only take time.
        let mode = if self.compression != Compression::None && !shrinks(&data[before..])? {
            Mode::Fast
        } else {
            self.mode
        };
        match self.compression {
            Compression::None => Ok(data),
            Compression::Gz => deflate(&data, before, deflate::level(mode), false),
            Compression::Bz2 => {
                let level = if mode == Mode::Fast { 1 } else { 9 };
                let mut packed = BzEncoder::new(Vec::new(), bzip2::Compression::new(level));
                feed(&mut packed, &data, &step)?;
                packed.finish().map_err(failed)
            }
            Compression::Xz => {
                let (level, window, _) = lzma_settings(mode);
                let mut options = XzOptions::with_preset(level);
                options.set_check_sum_type(CheckType::Crc64);
                options.lzma_options.dict_size =
                    data.len().min(window as usize).next_power_of_two().max(4096) as u32;
                let mut packed = XzWriter::new(Vec::new(), options).map_err(failed)?;
                feed(&mut packed, &data, &step)?;
                packed.finish().map_err(failed)
            }
            Compression::Zst => {
                let (level, window) = mode.zstd();
                zstd_compress(&data, level, window, true, &step)
            }
        }
    }
}

enum Job {
    /// The first `before` bytes are from the piece before.
    Piece { data: Vec<u8>, before: usize },
    /// A file begins here that is too large to be read before it is written.
    Mark,
    /// That file can't be read to its end.
    Forget,
}

enum Done {
    Piece { data: Vec<u8>, crc: Crc, len: u64 },
    Mark,
    Forget,
}

/// Cuts everything into pieces.
pub(crate) struct Stream<'a> {
    buffer: Vec<u8>,
    piece: usize,
    /// The end of the last piece, if that helps with the next one.
    last: Vec<u8>,
    window: usize,
    read: u64,
    is_empty: bool,
    emit: Emit<'a, Job>,
    stop: Stop<'a>,
}

impl<'a> Stream<'a> {
    fn new(how: &How, emit: Emit<'a, Job>, stop: Stop<'a>) -> Self {
        let window = if how.compression == Compression::Gz { WINDOW } else { 0 };
        let (buffer, last) = (Vec::new(), Vec::new());
        Self { buffer, piece: how.piece, last, window, read: 0, is_empty: true, emit, stop }
    }

    /// Adds blocks that are complete.
    pub fn put(&mut self, blocks: &[u8]) -> Result<()> {
        self.buffer.extend(blocks);
        self.send_full()
    }

    /// Adds exactly this many bytes, which end with a block.
    pub fn copy(&mut self, data: &mut dyn Read, size: u64) -> Result<()> {
        let read = self.content(data, size, self.read)?.map_err(problem)?;
        self.read += read;
        if read == size { Ok(()) } else { Err(Error::damaged(NO_END)) }
    }

    fn tar(&mut self, items: Vec<ScanItem>, mut written: Written) -> Result<Written> {
        if items.is_empty() && self.is_empty && self.buffer.is_empty() {
            // Without any file, nobody would see that this is a tar.
            self.buffer.extend(header("./", b'5', "", 0, 0, 0o755));
        }
        for item in items {
            if (self.stop)() {
                return Err(Error::Cancelled);
            }
            let ItemKind::File { size, .. } = item.kind else {
                self.buffer.extend(header_of(&item, 0));
                written.add(None);
                self.send_full()?;
                continue;
            };
            let added = if size > self.piece as u64 {
                self.large_file(&item, size)?
            } else {
                self.small_file(&item, size)
            };
            self.read += size;
            match added {
                Ok(size) => written.add(Some(size)),
                Err(e) => {
                    written.unreadable(Skipped { path: item.source, reason: e.to_string() });
                }
            }
            self.send_full()?;
        }
        self.buffer.extend([0; 2 * BLOCK]);
        self.finish()?;
        Ok(written)
    }

    /// The type of the archive has room for the content of one file, and nothing else.
    fn single_file(&mut self, items: Vec<ScanItem>, mut written: Written) -> Result<Written> {
        let Some(ScanItem { source, .. }) = items.into_iter().next() else {
            return Err(Error::NothingToPack);
        };
        let at = |e| Error::Io { path: source.clone(), source: e };
        let file = File::open(&source).map_err(at)?;
        let read = self.content(&mut &file, u64::MAX, 0)?.map_err(at)?;
        self.finish()?;
        written.add(Some(read));
        Ok(written)
    }

    fn small_file(&mut self, item: &ScanItem, size: u64) -> io::Result<u64> {
        /// In case it has grown since it was found.
        const MOST: u64 = 64 << 20;
        let start = self.buffer.len();
        self.buffer.extend(header_of(item, size));
        let content = self.buffer.len();
        if let Err(e) = read_all(&item.source, 2 * size + MOST, &mut self.buffer) {
            self.buffer.truncate(start);
            return Err(e);
        }
        let read = (self.buffer.len() - content) as u64;
        // Has the same length as the first one.
        self.buffer[start..content].copy_from_slice(&header_of(item, read));
        self.fill_block(read);
        Ok(read)
    }

    /// The inner result is about reading the file.
    fn large_file(&mut self, item: &ScanItem, size: u64) -> Result<io::Result<u64>> {
        let file = match File::open(&item.source) {
            Ok(file) => file,
            Err(e) => return Ok(Err(e)),
        };
        self.send()?;
        (self.emit)(Job::Mark, self.read)?;
        self.buffer.extend(header_of(item, size));
        let read = self.content(&mut &file, size, self.read)?;
        // The size stands before the content, so there must be exactly that much.
        let read = read.and_then(|read| {
            let became_shorter = || io::Error::other("it changed while it was being packed");
            if read == size { Ok(read) } else { Err(became_shorter()) }
        });
        if read.is_ok() {
            self.fill_block(size);
        } else {
            self.buffer.clear();
            self.last.clear();
            (self.emit)(Job::Forget, self.read + size)?;
        }
        Ok(read)
    }

    /// Adds at most `most` bytes of this. `before` is how much was read before it.
    fn content(&mut self, data: &mut dyn Read, most: u64, before: u64) -> Result<io::Result<u64>> {
        let mut read = 0;
        loop {
            if (self.stop)() {
                return Err(Error::Cancelled);
            }
            let room = self.piece.saturating_sub(self.buffer.len()).max(1) as u64;
            let n = match (&mut *data).take(room.min(most - read)).read_to_end(&mut self.buffer) {
                Ok(n) => n as u64,
                Err(e) => return Ok(Err(e)),
            };
            if n == 0 {
                return Ok(Ok(read));
            }
            read += n;
            if self.buffer.len() >= self.piece {
                let at = std::mem::replace(&mut self.read, before + read);
                self.send()?;
                self.read = at;
            }
        }
    }

    fn fill_block(&mut self, size: u64) {
        let rest = (size % BLOCK as u64) as usize;
        self.buffer.resize(self.buffer.len() + (BLOCK - rest) % BLOCK, 0);
    }

    /// Sends what is enough for whole pieces.
    fn send_full(&mut self) -> Result<()> {
        while self.buffer.len() >= self.piece {
            let rest = self.buffer.split_off(self.piece);
            self.send()?;
            self.buffer = rest;
        }
        Ok(())
    }

    fn send(&mut self) -> Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.is_empty = false;
        let mut data = std::mem::take(&mut self.buffer);
        let before = self.last.len();
        if before > 0 {
            data = [&self.last[..], &data].concat();
        }
        self.last.clear();
        self.last.extend(&data[data.len() - data.len().min(self.window)..]);
        (self.emit)(Job::Piece { data, before }, self.read)
    }

    fn finish(&mut self) -> Result<()> {
        self.send()?;
        // Even an empty file has a start and an end when it is compressed.
        if self.is_empty {
            (self.emit)(Job::Piece { data: Vec::new(), before: 0 }, self.read)?;
        }
        Ok(())
    }
}

pub(crate) const BLOCK: usize = 512;
const BILLION: i64 = 1_000_000_000;

/// Always has the same length for the same item, if the size is below 8 GB.
fn header_of(item: &ScanItem, size: u64) -> Vec<u8> {
    let (kind, target, mode) = match &item.kind {
        ItemKind::File { .. } => (b'0', "", 0o644),
        ItemKind::Dir => (b'5', "", 0o755),
        ItemKind::Link { target, .. } => (b'2', &**target, 0o777),
    };
    let name = match item.kind {
        ItemKind::Dir => Cow::Owned(format!("{}/", item.stored)),
        _ => Cow::Borrowed(&*item.stored),
    };
    let mode = if item.readonly { mode & !0o222 } else { mode };
    header(&name, kind, target, size, item.modified_ns, mode)
}

/// What doesn't fit into the old header stands in front of it, in the way that POSIX defined.
fn header(name: &str, kind: u8, target: &str, size: u64, date: i64, mode: u32) -> Vec<u8> {
    const LONGEST_NAME: usize = 100;
    const MOST: u64 = 0o77_777_777_777;
    let (seconds, part) = (date.div_euclid(BILLION), date.rem_euclid(BILLION));
    let mut records = Vec::new();
    for (key, name) in [("path", name), ("linkpath", target)] {
        if name.len() > LONGEST_NAME || !name.is_ascii() {
            records.extend(record(key.as_bytes(), name.as_bytes()));
        }
    }
    if size > MOST {
        records.extend(record(b"size", size.to_string().as_bytes()));
    }
    if part != 0 || !(0..=MOST as i64).contains(&seconds) {
        let sign = if date < 0 { "-" } else { "" };
        let date = date.unsigned_abs();
        let (whole, part) = (date / BILLION as u64, date % BILLION as u64);
        records.extend(record(b"mtime", format!("{sign}{whole}.{part:09}").as_bytes()));
    }
    let date = u64::try_from(seconds).unwrap_or(0).min(MOST);
    let main = old_header(name, kind, target, size.min(MOST), date, mode);
    if records.is_empty() {
        return main.to_vec();
    }
    let len = records.len();
    records.resize(len.next_multiple_of(BLOCK), 0);
    let short = format!("PaxHeaders/{}", name.trim_end_matches('/'));
    let before = old_header(&short, b'x', "", len as u64, date, 0o644);
    [&before[..], &records, &main].concat()
}

/// `len key=value`, where the length counts itself.
pub(crate) fn record(key: &[u8], value: &[u8]) -> Vec<u8> {
    let rest = [b" ", key, b"=", value, b"\n"].concat();
    let mut len = rest.len();
    while len != rest.len() + len.to_string().len() {
        len = rest.len() + len.to_string().len();
    }
    [len.to_string().as_bytes(), &rest].concat()
}

pub(crate) fn old_header(
    name: &str,
    kind: u8,
    target: &str,
    size: u64,
    date: u64,
    mode: u32,
) -> [u8; BLOCK] {
    let mut header = [0; BLOCK];
    let mut put = |at: usize, most: usize, text: &str| {
        let end = text.floor_char_boundary(most);
        header[at..at + end].copy_from_slice(&text.as_bytes()[..end]);
    };
    put(0, 100, name);
    put(100, 8, &format!("{mode:07o}"));
    put(108, 8, "0000000");
    put(116, 8, "0000000");
    put(124, 12, &format!("{size:011o}"));
    put(136, 12, &format!("{date:011o}"));
    put(157, 100, target);
    put(257, 6, "ustar");
    put(263, 2, "00");
    header[156] = kind;
    set_sum(&mut header);
    header
}

pub(crate) fn set_sum(header: &mut [u8; BLOCK]) {
    header[148..156].fill(b' ');
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_count_their_own_length() {
        assert_eq!(record(b"path", b"a"), b"9 path=a\n");
        for len in 80..1100 {
            let record = record(b"path", "a".repeat(len).as_bytes());
            let number = str::from_utf8(&record).unwrap().split(' ').next().unwrap();
            assert_eq!(number.parse(), Ok(record.len()));
        }
    }

    #[test]
    fn unusual_sizes_and_dates_are_kept() {
        for (size, date) in [
            (0, 0),
            (0o77_777_777_777, 1_500_000_000_000_000_000),
            (0o100_000_000_000, 1_500_000_000_123_456_700),
            (20_000_000_000, -1_250_000_000),
            (1, i64::MIN),
            (1, i64::MAX),
        ] {
            let bytes = header("ünï", b'0', "", size, date, 0o644);
            let mut archive = tar::Archive::new(&bytes[..]);
            let mut file = archive.entries().unwrap().next().unwrap().unwrap();
            assert_eq!(file.size(), size);
            assert_eq!(&*file.path_bytes(), "ünï".as_bytes());
            let records = file.pax_extensions().unwrap().unwrap().map(|record| record.unwrap());
            let exact = records
                .filter(|r| r.key() == Ok("mtime"))
                .find_map(|record| record.value().ok().map(str::to_owned));
            let seconds = date.div_euclid(BILLION);
            match exact {
                None => assert_eq!(file.header().mtime().unwrap() as i64 * BILLION, date),
                Some(text) => {
                    let whole: f64 = text.parse().unwrap();
                    assert!((whole.floor() - seconds as f64).abs() <= 1.0, "{text} {date}");
                }
            }
        }
    }
}

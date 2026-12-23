//! `.zip`. Every file is compressed on its own, large ones in pieces, on all cores.
//!
//! Always Deflate, because every program reads that. Passwords use AES-256; the older
//! encryption can be broken in minutes.

use std::fs::File;
use std::io::{self, Read, SeekFrom};
use std::os::windows::fs::FileExt;
use std::path::Path;

use flate2::Crc;

use super::aes::Lock;
use super::deflate::{self, WINDOW, deflate};
use super::pipeline::{self, Emit, Part, Stop};
use super::{Target, Written};
use crate::codec::shrinks;
use crate::scan::{FileKind, ItemKind, Scan, ScanItem};
use crate::{Error, PackOptions, Password, Progress, Result, Skipped, winfs};

/// Files up to this size are read and compressed by one worker, larger ones in pieces.
const PIECE: usize = 1 << 20;

const STORED: u16 = 0;
const DEFLATED: u16 = 8;

pub(super) fn write(
    mut scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    /// More than enough for what is read and compressed around one worker.
    const PER_WORKER: u64 = 16 << 20;
    let total = scan.total_bytes;
    let fits = usize::try_from(opts.memory_limit / PER_WORKER).unwrap_or(usize::MAX);
    let workers = fits.clamp(1, opts.threads.max(1));
    let (level, password) = (deflate::level(opts.mode), opts.password.as_ref());
    let mut written = Written::new(&mut scan);
    let mut zip = Container { out, at: 0, list: Vec::new(), count: 0 };
    let mut large: Option<Large> = None;
    pipeline::run(
        (total, workers),
        progress,
        |emit, stop| read_files(scan.items, emit, stop),
        |job, part| compress(job, level, password, part),
        |done, read| {
            match done {
                Done::Files(files) => {
                    for file in files {
                        match file {
                            Ok((head, data)) => {
                                written.add(&head);
                                zip.add(head, &data)?;
                            }
                            Err(skipped) => written.unreadable(skipped),
                        }
                    }
                }
                Done::Start(head) => {
                    let lock = password.map(Lock::new).transpose()?;
                    large = Some(Large::start(&mut zip, *head, lock)?);
                }
                Done::Piece { data, crc, len } => {
                    if let Some(large) = &mut large {
                        large.add(&mut zip, data, &crc, len)?;
                    }
                }
                Done::End => {
                    if let Some(large) = large.take() {
                        let start = large.head.at;
                        let head = large.finish(&mut zip)?;
                        if head.fits() {
                            written.add(&head);
                            zip.finish_file(head)?;
                        } else {
                            zip.cut(start)?;
                            written.unreadable(Skipped {
                                path: head.item.source,
                                reason: GREW.into(),
                            });
                        }
                    }
                }
                Done::Fail(skipped) => {
                    if let Some(large) = large.take() {
                        zip.cut(large.head.at)?;
                    }
                    written.unreadable(skipped);
                }
            }
            progress.update(read.min(total), total, zip.at);
            Ok(())
        },
    )?;
    zip.finish()?;
    Ok(written)
}

const GREW: &str = "it grew while it was being packed";

impl Written {
    fn add(&mut self, head: &Head) {
        self.entries += 1;
        if let ItemKind::File { .. } = head.item.kind {
            self.files += 1;
            self.raw_bytes += head.size;
        }
    }
}

enum Job {
    /// Small files, folders and links.
    Items(Vec<ScanItem>),
    /// A large file, which its pieces follow.
    Start(Box<Head>),
    /// The first `before` bytes are from the piece before.
    Piece {
        data: Vec<u8>,
        before: usize,
        method: u16,
    },
    End,
    /// This file can't be read, or not to its end.
    Fail(Skipped),
}

type Packed = (Head, Vec<u8>);

enum Done {
    Files(Vec<std::result::Result<Packed, Skipped>>),
    Start(Box<Head>),
    Piece { data: Vec<u8>, crc: Crc, len: u64 },
    End,
    Fail(Skipped),
}

fn read_files(items: Vec<ScanItem>, emit: Emit<Job>, stop: Stop) -> Result<()> {
    const AT_ONCE: usize = 100;
    let (mut few, mut bytes, mut read) = (Vec::new(), 0, 0);
    for item in items {
        if stop() {
            return Err(Error::Cancelled);
        }
        let size = match item.kind {
            ItemKind::File { size, kind } if size > PIECE as u64 => {
                if !few.is_empty() {
                    emit(Job::Items(std::mem::take(&mut few)), read)?;
                    bytes = 0;
                }
                let path = item.source.clone();
                let result = read_large(item, kind, read, emit)?;
                read += size;
                let last = match result {
                    Ok(()) => Job::End,
                    Err(e) => Job::Fail(Skipped { path, reason: e.to_string() }),
                };
                emit(last, read)?;
                continue;
            }
            ItemKind::File { size, .. } => size,
            _ => 0,
        };
        few.push(item);
        (bytes, read) = (bytes + size, read + size);
        if bytes >= PIECE as u64 || few.len() >= AT_ONCE {
            emit(Job::Items(std::mem::take(&mut few)), read)?;
            bytes = 0;
        }
    }
    if few.is_empty() { Ok(()) } else { emit(Job::Items(few), read) }
}

/// The inner result is about this file alone.
fn read_large(
    item: ScanItem,
    kind: FileKind,
    before: u64,
    emit: Emit<Job>,
) -> Result<io::Result<()>> {
    let ItemKind::File { size, .. } = item.kind else { return Ok(Ok(())) };
    let start = || {
        let file = File::open(&item.source)?;
        let shrinks = kind != FileKind::Packed && seems_to_shrink(&file, size)?;
        Ok((file, if shrinks { DEFLATED } else { STORED }))
    };
    let (file, method) = match start() {
        Ok(started) => started,
        Err(e) => return Ok(Err(e)),
    };
    emit(Job::Start(Box::new(Head::new(item, method))), before)?;
    let (mut read, mut last) = (0, Vec::new());
    loop {
        let mut data = Vec::with_capacity(last.len() + PIECE);
        data.append(&mut last);
        let window = data.len();
        match (&file).take(PIECE as u64).read_to_end(&mut data) {
            Ok(0) => return Ok(Ok(())),
            Ok(n) => read += n as u64,
            Err(e) => return Ok(Err(e)),
        }
        if method == DEFLATED {
            last.extend(&data[data.len().saturating_sub(WINDOW)..]);
        }
        // More than expected if the file grows meanwhile.
        emit(Job::Piece { data, before: window, method }, before + read.min(size))?;
    }
}

/// Looks at samples from everywhere in the file.
fn seems_to_shrink(file: &File, size: u64) -> io::Result<bool> {
    const SAMPLES: u64 = 16;
    const SAMPLE: usize = 32 << 10;
    let mut samples = vec![0; SAMPLES as usize * SAMPLE];
    let mut len = 0;
    for i in 0..SAMPLES {
        len += file.seek_read(&mut samples[len..][..SAMPLE], size / SAMPLES * i)?;
    }
    // Reading at a place has moved the file's own one.
    io::Seek::seek(&mut &*file, SeekFrom::Start(0))?;
    Ok(shrinks(&samples[..len]).unwrap_or(true))
}

fn compress(job: Job, level: u32, password: Option<&Password>, part: &Part) -> Result<Done> {
    Ok(match job {
        Job::Items(items) => {
            let size = |item: &ScanItem| match item.kind {
                ItemKind::File { size, .. } => size,
                _ => 0,
            };
            let total = items.iter().map(size).sum();
            let mut done = 0;
            let pack = |item: ScanItem| {
                done += size(&item);
                let packed = pack_item(item, level, password)?;
                if part.done(done, total) { Err(Error::Cancelled) } else { Ok(packed) }
            };
            Done::Files(items.into_iter().map(pack).collect::<Result<_>>()?)
        }
        Job::Piece { data, before, method } => {
            let mut crc = Crc::new();
            crc.update(&data[before..]);
            let len = (data.len() - before) as u64;
            let data =
                if method == DEFLATED { deflate(&data, before, level, false)? } else { data };
            Done::Piece { data, crc, len }
        }
        Job::Start(head) => Done::Start(head),
        Job::End => Done::End,
        Job::Fail(skipped) => Done::Fail(skipped),
    })
}

/// Reads and compresses a small file. A folder has no content, and a link's is its target.
fn pack_item(
    item: ScanItem,
    level: u32,
    password: Option<&Password>,
) -> Result<std::result::Result<Packed, Skipped>> {
    let (content, is_packed) = match &item.kind {
        ItemKind::Dir => (Vec::new(), true),
        ItemKind::Link { target, .. } => (target.clone().into_bytes(), true),
        ItemKind::File { size, kind } => match read_small(&item.source, *size) {
            Ok(content) => (content, *kind == FileKind::Packed),
            Err(e) => return Ok(Err(Skipped { path: item.source, reason: e.to_string() })),
        },
    };
    // Links are read before anybody asks for a password, and names aren't secret here.
    let password = password.filter(|_| matches!(item.kind, ItemKind::File { .. }));
    let mut crc = Crc::new();
    crc.update(&content);
    let mut head = Head::new(item, STORED);
    head.size = content.len() as u64;
    let mut data = content;
    if !is_packed && !data.is_empty() {
        let packed = deflate(&data, 0, level, true)?;
        if packed.len() < data.len() {
            (data, head.method) = (packed, DEFLATED);
        }
    }
    if let Some(password) = password.filter(|_| !data.is_empty()) {
        let (mut lock, start) = Lock::new(password)?;
        lock.encrypt(&mut data);
        data = [&start[..], &data, &lock.finish()].concat();
        head.is_locked = true;
    }
    (head.crc, head.packed) = (crc.sum(), data.len() as u64);
    Ok(Ok((head, data)))
}

fn read_small(path: &Path, size: u64) -> io::Result<Vec<u8>> {
    const MOST: u64 = 64 << 20;
    let mut content = Vec::with_capacity(size as usize + 1);
    let read = File::open(path)?.take(MOST).read_to_end(&mut content)?;
    if (read as u64) < MOST { Ok(content) } else { Err(io::Error::other(GREW)) }
}

/// A file that is written piece by piece.
struct Large {
    head: Head,
    crc: Crc,
    lock: Option<Lock>,
    data_at: u64,
}

impl Large {
    fn start(zip: &mut Container, mut head: Head, lock: Option<(Lock, [u8; 18])>) -> Result<Self> {
        /// Compressed data can be a little larger than the file.
        const MAYBE_TOO_LARGE: u64 = 0xf000_0000;
        let ItemKind::File { size, .. } = head.item.kind else { return Err(Error::NothingToPack) };
        head.is_locked = lock.is_some();
        head.has_long_sizes = size >= MAYBE_TOO_LARGE;
        zip.start_file(&mut head)?;
        let data_at = zip.at;
        let lock = match lock {
            Some((lock, start)) => {
                zip.put(&start)?;
                Some(lock)
            }
            None => None,
        };
        Ok(Self { head, crc: Crc::new(), lock, data_at })
    }

    fn add(&mut self, zip: &mut Container, mut data: Vec<u8>, crc: &Crc, len: u64) -> Result<()> {
        self.crc.combine(crc);
        self.head.size += len;
        if let Some(lock) = &mut self.lock {
            lock.encrypt(&mut data);
        }
        zip.put(&data)
    }

    fn finish(mut self, zip: &mut Container) -> Result<Head> {
        if self.head.method == DEFLATED {
            self.add(zip, deflate::END.to_vec(), &Crc::new(), 0)?;
        }
        if let Some(lock) = self.lock {
            zip.put(&lock.finish())?;
        }
        self.head.crc = self.crc.sum();
        self.head.packed = zip.at - self.data_at;
        Ok(self.head)
    }
}

/// What the archive says about a file.
struct Head {
    item: ScanItem,
    method: u16,
    crc: u32,
    size: u64,
    packed: u64,
    is_locked: bool,
    /// Whether there is room for sizes above 4 GB before the data.
    has_long_sizes: bool,
    /// Where it starts in the archive.
    at: u64,
}

/// Stands for a number that needs more than 32 bits and is somewhere else.
const TOO_LARGE: u32 = u32::MAX;

fn short(number: u64) -> [u8; 4] {
    u32::try_from(number).unwrap_or(TOO_LARGE).to_le_bytes()
}

impl Head {
    fn new(item: ScanItem, method: u16) -> Self {
        let (crc, size, packed, at) = (0, 0, 0, 0);
        Self { item, method, crc, size, packed, is_locked: false, has_long_sizes: false, at }
    }

    fn fits(&self) -> bool {
        self.has_long_sizes || self.size.max(self.packed) < TOO_LARGE.into()
    }

    fn name(&self) -> String {
        let slash = if self.item.kind == ItemKind::Dir { "/" } else { "" };
        format!("{}{slash}", self.item.stored)
    }

    /// The part that is the same before the data and in the list.
    fn common(&self, sizes: [[u8; 4]; 2], extra: &[u8]) -> Vec<u8> {
        const IS_LOCKED: u16 = 1;
        const NAME_IS_UTF8: u16 = 0x800;
        const AES: u16 = 99;
        let name = self.name();
        let needs: u16 = match self {
            Self { is_locked: true, .. } => 51,
            Self { has_long_sizes: true, .. } => 45,
            _ => 20,
        };
        let flags = if self.is_locked { IS_LOCKED } else { 0 }
            | if name.is_ascii() { 0 } else { NAME_IS_UTF8 };
        let method = if self.is_locked { AES } else { self.method };
        let (date, time) = dos_date(self.item.modified_ns);
        // It would tell something about the content.
        let crc = if self.is_locked { 0 } else { self.crc };
        let numbers = [needs, flags, method, time, date].map(u16::to_le_bytes);
        let lengths = [name.len() as u16, extra.len() as u16].map(u16::to_le_bytes);
        [&numbers.concat()[..], &crc.to_le_bytes(), &sizes.concat(), &lengths.concat()].concat()
    }

    fn aes_field(&self) -> Vec<u8> {
        /// Of the definition. Has no checksum of the content.
        const VERSION: u8 = 2;
        const AES_256: u8 = 3;
        let [a, b] = self.method.to_le_bytes();
        let field = [1, 0x99, 7, 0, VERSION, 0, b'A', b'E', AES_256, a, b];
        if self.is_locked { field.to_vec() } else { Vec::new() }
    }

    /// What stands before the data.
    fn before_data(&self) -> Vec<u8> {
        let mut extra = self.aes_field();
        let sizes = if self.has_long_sizes {
            extra.extend([1, 0, 16, 0]);
            extra.extend([self.size, self.packed].map(u64::to_le_bytes).concat());
            [TOO_LARGE.to_le_bytes(); 2]
        } else {
            [short(self.packed), short(self.size)]
        };
        let common = self.common(sizes, &extra);
        [b"PK\x03\x04", &common[..], self.name().as_bytes(), &extra].concat()
    }

    /// Its line in the list at the end.
    fn in_list(&self) -> Vec<u8> {
        const MADE_BY: u8 = 63;
        const WINDOWS: u8 = 0;
        const UNIX: u8 = 3;
        const UNIX_LINK: u32 = 0o120_777 << 16;
        const FOLDER: u32 = 0x10;
        const ARCHIVE: u32 = 0x20;
        let ScanItem { kind, readonly, hidden, modified_ns, .. } = &self.item;
        let flags =
            if *readonly { winfs::READONLY } else { 0 } | if *hidden { winfs::HIDDEN } else { 0 };
        let (system, attributes) = match kind {
            ItemKind::Dir => (WINDOWS, FOLDER | flags),
            ItemKind::File { .. } => (WINDOWS, ARCHIVE | flags),
            ItemKind::Link { .. } => (UNIX, UNIX_LINK),
        };
        let long: Vec<_> = [self.size, self.packed, self.at]
            .into_iter()
            .filter(|&number| number >= TOO_LARGE.into())
            .flat_map(u64::to_le_bytes)
            .collect();
        let mut extra = self.aes_field();
        if !long.is_empty() {
            extra.extend([1, 0, long.len() as u8, 0]);
            extra.extend(long);
        }
        // The exact date in UTC. There is also room for when it was read and made.
        if let Some(date) = winfs::ns_to_file_time(*modified_ns) {
            extra.extend([0x0a, 0, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0]);
            extra.extend([date.to_le_bytes(); 3].concat());
        }
        let common = self.common([short(self.packed), short(self.size)], &extra);
        let start = [&b"PK\x01\x02"[..], &[MADE_BY, system], &common, &[0; 6]].concat();
        let end = [attributes.to_le_bytes(), short(self.at)].concat();
        [&start[..], &end, self.name().as_bytes(), &extra].concat()
    }
}

/// Day and time in local time, to 2 seconds. Reaches from 1980 to 2107.
fn dos_date(ns: i64) -> (u16, u16) {
    const FIRST: (u16, u16) = (1 << 5 | 1, 0);
    let Some(((year, month, day), (hour, minute, second))) = winfs::utc_ns_to_local(ns) else {
        return FIRST;
    };
    match year.checked_sub(1980) {
        None => FIRST,
        Some(years) => (
            years.min(127) << 9 | u16::from(month) << 5 | u16::from(day),
            u16::from(hour) << 11 | u16::from(minute) << 5 | (u16::from(second) / 2),
        ),
    }
}

struct Container<'a> {
    out: &'a mut dyn Target,
    at: u64,
    list: Vec<u8>,
    count: u64,
}

impl Container<'_> {
    fn put(&mut self, data: &[u8]) -> Result<()> {
        self.out.write_all(data)?;
        self.at += data.len() as u64;
        Ok(())
    }

    /// Adds a file whose data is complete.
    fn add(&mut self, mut head: Head, data: &[u8]) -> Result<()> {
        self.start_file(&mut head)?;
        self.put(data)?;
        self.add_to_list(&head);
        Ok(())
    }

    fn start_file(&mut self, head: &mut Head) -> Result<()> {
        head.at = self.at;
        self.put(&head.before_data())
    }

    /// Now that they are known, writes the sizes before the data.
    fn finish_file(&mut self, head: Head) -> Result<()> {
        self.out.seek(SeekFrom::Start(head.at))?;
        self.out.write_all(&head.before_data())?;
        self.out.seek(SeekFrom::Start(self.at))?;
        self.add_to_list(&head);
        Ok(())
    }

    fn add_to_list(&mut self, head: &Head) {
        self.list.extend(head.in_list());
        self.count += 1;
    }

    /// Forgets what comes after `len`.
    fn cut(&mut self, len: u64) -> Result<()> {
        self.out.cut(len)?;
        self.at = len;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        let (at, size, count) = (self.at, self.list.len() as u64, self.count);
        let mut end = std::mem::take(&mut self.list);
        let short_count = u16::try_from(count).unwrap_or(u16::MAX);
        if short_count == u16::MAX || at.max(size) >= TOO_LARGE.into() {
            let long = [&44u64.to_le_bytes()[..], &[63, 0, 45, 0], &[0; 8]].concat();
            let numbers = [count, count, size, at].map(u64::to_le_bytes).concat();
            end.extend([b"PK\x06\x06", &long[..], &numbers].concat());
            let place = (at + size).to_le_bytes();
            end.extend([b"PK\x06\x07", &[0; 4][..], &place, &1u32.to_le_bytes()].concat());
        }
        let count = short_count.to_le_bytes();
        end.extend([b"PK\x05\x06", &[0; 4][..], &count, &count].concat());
        end.extend([&short(size)[..], &short(at), &[0; 2]].concat());
        self.put(&end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::EntryKind;
    use crate::{Archive, Mode, PackKind};
    use std::io::{Cursor, Seek, Write};
    use std::process::Command;

    impl Target for Cursor<Vec<u8>> {
        fn cut(&mut self, len: u64) -> io::Result<()> {
            self.get_mut().truncate(len as usize);
            self.set_position(len);
            Ok(())
        }
    }

    fn item(stored: &str, kind: ItemKind) -> ScanItem {
        ScanItem {
            source: env!("CARGO_MANIFEST_DIR").into(),
            stored: stored.into(),
            kind,
            modified_ns: 1_614_834_368_000_000_000,
            readonly: false,
            hidden: false,
        }
    }

    #[test]
    fn there_can_be_more_files_than_the_old_format_could_count() {
        let dir = tempfile::tempdir().unwrap();
        let (empty, path) = (dir.path().join("empty"), dir.path().join("a.zip"));
        std::fs::write(&empty, "").unwrap();
        let kind = ItemKind::File { size: 0, kind: FileKind::Text };
        let file =
            |i| ScanItem { source: empty.clone(), ..item(&format!("{i}.txt"), kind.clone()) };
        // Below, at and above the largest number that fits.
        for count in [65_534, 65_535, 70_000] {
            let scan = Scan { items: (0..count).map(file).collect(), ..Default::default() };
            let mut out = Cursor::new(Vec::new());
            let opts = PackOptions { kind: PackKind::Zip, ..PackOptions::new(Mode::Fast) };
            assert_eq!(write(scan, &mut out, &opts, &()).unwrap().files, count);
            std::fs::write(&path, out.into_inner()).unwrap();
            assert_eq!(Archive::open(&path).unwrap().entries().len() as u64, count);
            let tested = Command::new("7z").args(["t", "-sccUTF-8"]).arg(&path).output().unwrap();
            let text = String::from_utf8(tested.stdout).unwrap();
            assert!(tested.status.success() && text.contains(&format!("Files: {count}")), "{text}");
            let script = "import sys, zipfile; print(len(zipfile.ZipFile(sys.argv[1]).namelist()))";
            let python = Command::new("python").args(["-I", "-c", script]).arg(&path).output();
            let text = String::from_utf8(python.unwrap().stdout).unwrap();
            assert_eq!(text.trim(), count.to_string());
        }
    }

    /// What Windows lets this user make on the disk doesn't matter here.
    #[test]
    fn links_are_stored_as_links() {
        let link = |target: &str, is_dir| ItemKind::Link { target: target.into(), is_dir };
        for password in [None, Some("secret")] {
            let items = vec![
                item("folder", ItemKind::Dir),
                item("to folder", link("folder", true)),
                item("folder/up", link("../ünï.txt", false)),
            ];
            let scan = Scan { items, ..Default::default() };
            let mut out = Cursor::new(Vec::new());
            let password = password.map(|text: &str| Password::new(text.into()));
            let opts =
                PackOptions { kind: PackKind::Zip, password, ..PackOptions::new(Mode::Fast) };
            let written = write(scan, &mut out, &opts, &()).unwrap();
            assert_eq!((written.entries, written.files), (3, 0));
            out.flush().unwrap();
            assert_eq!(out.stream_position().unwrap(), out.get_ref().len() as u64);

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.zip");
            std::fs::write(&path, out.into_inner()).unwrap();
            let archive = Archive::open(&path).unwrap();
            let kinds: Vec<_> = archive.entries().iter().map(|e| e.kind.clone()).collect();
            let link = |target: &str, is_dir| EntryKind::Link { target: target.into(), is_dir };
            let want = [EntryKind::Dir, link("folder", true), link("../ünï.txt", false)];
            assert_eq!(kinds, want);
            let list = Command::new("7z").args(["l", "-slt", "-sccUTF-8"]).arg(&path).output();
            let list = String::from_utf8(list.unwrap().stdout).unwrap();
            assert_eq!(list.matches("lrwxrwxrwx").count(), 2, "{list}");
        }
    }
}

//! `.7z`. Files of one kind share blocks, and every core packs a block of its own.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Error as SevenError, NtTime,
    PreparedBlock, SourceReader, prepare_block,
};

use super::pipeline::{self, Emit, Part, Stop};
use super::{Target, Written, lzma_settings, read_all, seems_to_shrink};
use crate::codec::shrinks_far;
use crate::scan::{FileKind, ItemKind, Scan, ScanItem};
use crate::{Error, PackOptions, Progress, Result, Skipped, winfs};

pub(super) fn write(
    scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let how = How::new(opts);
    let mut archive = ArchiveWriter::new(Output(out)).map_err(failed)?;
    let written = add_files(&mut archive, scan, &how, progress)?;
    finish(archive, &how)?;
    Ok(written)
}

pub(crate) fn finish(mut archive: ArchiveWriter<Output>, how: &How) -> Result<()> {
    // Also says how the list of names is encrypted.
    archive.set_content_methods(how.methods(FileKind::Other, true, how.lzma(0)));
    archive.finish()?;
    Ok(())
}

pub(crate) fn add_files(
    archive: &mut ArchiveWriter<Output>,
    mut scan: Scan,
    how: &How,
    progress: &dyn Progress,
) -> Result<Written> {
    let total = scan.total_bytes;
    let mut written = Written::new(&mut scan);
    let mut files = Vec::with_capacity(scan.items.len());
    for item in scan.items {
        match item.kind {
            ItemKind::File { size, kind } => files.push((item, size, kind)),
            ItemKind::Dir => {
                archive.push_archive_entry::<File>(entry(&item), None).map_err(failed)?;
                written.add(None);
            }
            ItemKind::Link { .. } => {
                let reason = "zipit can't pack links into .7z files".to_owned();
                written.skipped.push(Skipped { path: item.source, reason });
            }
        }
    }
    // A file can't be in two blocks. One that is larger than a block gets its own at the
    // end, on all cores.
    let (large, small): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|&(_, size, _)| size > how.block);
    let mut packed_bytes = 0;
    let mut finished = pipeline::run(
        (total, how.workers),
        progress,
        |emit, stop| make_blocks(small, how.block, emit, stop),
        |block, part| pack_block(block, how, part),
        |packed, read| {
            let Packed { block, empty, skipped } = packed;
            for file in empty {
                archive.push_archive_entry::<File>(file, None).map_err(failed)?;
                written.add(Some(0));
            }
            if let Some((block, sizes)) = block {
                packed_bytes += block.compressed_len() as u64;
                archive.push_prepared_block(block).map_err(failed)?;
                sizes.into_iter().for_each(|size| written.add(Some(size as u64)));
            }
            skipped.into_iter().for_each(|file| written.unreadable(file));
            progress.update(read, total, packed_bytes);
            Ok(())
        },
    )?;
    for (item, size, kind) in large {
        let file = Large { item: &item, size, kind, before: finished, total };
        match file.write(archive, how, progress)? {
            Ok((size, packed)) => {
                written.add(Some(size));
                packed_bytes += packed;
            }
            Err(e) => {
                written.unreadable(Skipped { path: item.source, reason: e.to_string() });
            }
        }
        finished += size;
        progress.update(finished, total, packed_bytes);
    }
    Ok(written)
}

pub(crate) fn failed(e: SevenError) -> Error {
    match e {
        SevenError::Io(e, _) => e.into(),
        e => Error::Compression(e.to_string()),
    }
}

/// The library goes back only to forget a file that failed, or at the end, to the start.
pub(crate) struct Output<'a>(pub &'a mut dyn Target);

impl Write for Output<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Seek for Output<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match to {
            SeekFrom::Start(at) if at > 0 => self.0.cut(at).map(|()| at),
            to => self.0.seek(to),
        }
    }
}

/// The settings of a mode.
pub(crate) struct How {
    level: u32,
    /// How far back the compression looks.
    window: u32,
    /// How many original bytes are packed together.
    pub block: u64,
    pub workers: usize,
    aes: Option<AesEncoderOptions>,
}

impl How {
    pub fn new(opts: &PackOptions) -> Self {
        let (level, window, block) = lzma_settings(opts.mode);
        // The block, its compressed form, and the tables, which are 12 times the window.
        let per_worker = 2 * block + 12 * u64::from(window);
        let fits = usize::try_from(opts.memory_limit / per_worker).unwrap_or(usize::MAX);
        let workers = fits.clamp(1, opts.threads.max(1));
        let aes = opts.password.as_ref().map(|key| AesEncoderOptions::new(key.as_str().into()));
        Self { level, window, block, workers, aes }
    }

    fn lzma(&self, size: u64) -> Lzma2Options {
        let mut options = Lzma2Options::from_level(self.level);
        // Extracting needs as much memory as the window has. The format can't store every
        // size, and the library rounds others down, which makes the block unreadable.
        let needed = size.min(self.window.into()).next_power_of_two();
        options.set_dictionary_size(needed as u32);
        options
    }

    /// In the order in which they are undone.
    fn methods(
        &self,
        kind: FileKind,
        shrinks: bool,
        lzma: Lzma2Options,
    ) -> Vec<EncoderConfiguration> {
        let mut methods: Vec<EncoderConfiguration> = Vec::new();
        methods.extend(self.aes.clone().map(Into::into));
        if shrinks {
            methods.push(lzma.into());
            if kind == FileKind::Executable {
                methods.push(EncoderMethod::BCJ_X86_FILTER.into());
            }
        } else {
            methods.push(EncoderMethod::COPY.into());
        }
        methods
    }
}

fn entry(item: &ScanItem) -> ArchiveEntry {
    const FOLDER: u32 = 0x10;
    const ARCHIVE: u32 = 0x20;
    let is_folder = item.kind == ItemKind::Dir;
    let mut entry = if is_folder {
        ArchiveEntry::new_directory(&item.stored)
    } else {
        ArchiveEntry::new_file(&item.stored)
    };
    if let Some(date) = winfs::ns_to_file_time(item.modified_ns) {
        entry.has_last_modified_date = true;
        entry.last_modified_date = NtTime::new(date);
    }
    entry.has_windows_attributes = true;
    entry.windows_attributes = if is_folder { FOLDER } else { ARCHIVE }
        | if item.readonly { winfs::READONLY } else { 0 }
        | if item.hidden { winfs::HIDDEN } else { 0 };
    entry
}

struct Block {
    kind: FileKind,
    files: Vec<ScanItem>,
    size: u64,
}

type Files = Vec<(ScanItem, u64, FileKind)>;

/// Returns how much there was to read.
fn make_blocks(files: Files, most: u64, emit: Emit<Block>, stop: Stop) -> Result<u64> {
    let mut read = 0;
    let mut block = Block { kind: FileKind::Text, files: Vec::new(), size: 0 };
    for (item, size, kind) in files {
        if stop() {
            return Err(Error::Cancelled);
        }
        if !block.files.is_empty() && (block.kind != kind || block.size + size > most) {
            read += block.size;
            emit(std::mem::replace(&mut block, Block { kind, files: Vec::new(), size: 0 }), read)?;
        }
        block.kind = kind;
        block.size += size;
        block.files.push(item);
    }
    if !block.files.is_empty() {
        read += block.size;
        emit(block, read)?;
    }
    Ok(read)
}

struct Packed {
    /// With the size of each file.
    block: Option<(PreparedBlock, Vec<usize>)>,
    /// Empty files don't belong to a block.
    empty: Vec<ArchiveEntry>,
    skipped: Vec<Skipped>,
}

fn pack_block(block: Block, how: &How, part: &Part) -> Result<Packed> {
    let mut packed = Packed { block: None, empty: Vec::new(), skipped: Vec::new() };
    let mut data = Vec::with_capacity(block.size as usize + 1);
    let (mut entries, mut ends) = (Vec::new(), Vec::new());
    for item in block.files {
        if part.done(0, block.size) {
            return Err(Error::Cancelled);
        }
        let start = data.len();
        // Some may have grown since they were found.
        if let Err(e) = read_all(&item.source, 2 * how.block, &mut data) {
            packed.skipped.push(Skipped { path: item.source, reason: e.to_string() });
        } else if data.len() == start {
            packed.empty.push(entry(&item));
        } else {
            entries.push(entry(&item));
            ends.push(data.len());
        }
    }
    if entries.is_empty() {
        return Ok(packed);
    }
    packed.block = Some(pack_data(&data, entries, &ends, block.kind, how, part)?);
    Ok(packed)
}

/// Packs files whose content is in `data` and ends at these places.
pub(crate) fn pack_data(
    data: &[u8],
    entries: Vec<ArchiveEntry>,
    ends: &[usize],
    kind: FileKind,
    how: &How,
    part: &Part,
) -> Result<(PreparedBlock, Vec<usize>)> {
    let size = data.len() as u64;
    let methods = how.methods(kind, shrinks_far(data)?, how.lzma(size));
    // Reading goes on as fast as the compression does.
    let done = RefCell::new((0, false));
    let step = |n: usize| {
        let mut done = done.borrow_mut();
        done.0 += n as u64;
        done.1 = part.done(done.0, size);
        done.1
    };
    let starts = [0].into_iter().chain(ends.iter().copied());
    let files = starts.zip(ends).map(|(start, &end)| &data[start..end]);
    let sizes = files.clone().map(<[u8]>::len).collect();
    let sources = files.map(|data| SourceReader::new(Stepwise { data, step: &step })).collect();
    match prepare_block(Arc::new(methods), entries, sources) {
        Ok(block) => Ok((block, sizes)),
        Err(_) if done.borrow().1 => Err(Error::Cancelled),
        Err(e) => Err(failed(e)),
    }
}

/// Tells `step` how much was read. If that returns true, reading fails.
struct Stepwise<'a> {
    data: &'a [u8],
    step: &'a dyn Fn(usize) -> bool,
}

impl Read for Stepwise<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(out)?;
        if (self.step)(n) { Err(io::Error::other("cancelled")) } else { Ok(n) }
    }
}

/// A file that is larger than a block.
struct Large<'a> {
    item: &'a ScanItem,
    size: u64,
    kind: FileKind,
    /// How much was finished before it, of what.
    before: u64,
    total: u64,
}

impl Large<'_> {
    /// Returns the size of the file, before and after. The inner result is about reading it.
    fn write(
        &self,
        archive: &mut ArchiveWriter<Output>,
        how: &How,
        progress: &dyn Progress,
    ) -> Result<io::Result<(u64, u64)>> {
        let started = File::open(&self.item.source).and_then(|file| {
            let shrinks = self.kind != FileKind::Packed && seems_to_shrink(&file, self.size)?;
            Ok((file, shrinks))
        });
        let (file, shrinks) = match started {
            Ok(started) => started,
            Err(e) => return Ok(Err(e)),
        };
        let file = BufReader::with_capacity(1 << 20, file);
        let how = (how, self.kind, shrinks);
        push_large(archive, entry(self.item), file, how, (self.before, self.total), progress)
    }
}

/// Packs a file of any size. Returns that size, before and after. The inner result is about
/// reading it.
pub(crate) fn push_large(
    archive: &mut ArchiveWriter<Output>,
    entry: ArchiveEntry,
    file: impl Read,
    (how, kind, shrinks): (&How, FileKind, bool),
    (before, total): (u64, u64),
    progress: &dyn Progress,
) -> Result<io::Result<(u64, u64)>> {
    let done = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut lzma = Lzma2Options::from_level_mt(how.level, how.workers as u32, how.block);
    lzma.set_dictionary_size(how.window);
    lzma.set_progress(Arc::clone(&done));
    lzma.set_cancellation(Arc::clone(&stop));
    archive.set_content_methods(how.methods(kind, shrinks, lzma));
    let mut problem = None;
    let source = Source {
        file,
        problem: &mut problem,
        stop: &stop,
        // Otherwise the compression counts.
        read: (!shrinks).then_some(&done),
    };
    // The library is busy for a long time without asking anybody.
    let (tell, told) = channel::<()>();
    let result = thread::scope(|s| {
        s.spawn(|| {
            let told = told;
            while told.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
                let done = done.load(Ordering::Relaxed);
                progress.working(before.saturating_add(done).min(total), total);
                if progress.cancelled() {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        });
        let _until_the_end = tell;
        archive
            .push_archive_entry(entry, Some(source))
            .map(|entry| (entry.size, entry.compressed_size))
    });
    match (result, problem) {
        _ if stop.load(Ordering::Relaxed) || progress.cancelled() => Err(Error::Cancelled),
        (Err(_), Some(e)) => Ok(Err(e)),
        (result, _) => result.map(Ok).map_err(failed),
    }
}

/// Remembers why it couldn't be read, so that it isn't mistaken for a problem with writing.
struct Source<'a, R> {
    file: R,
    problem: &'a mut Option<io::Error>,
    stop: &'a AtomicBool,
    read: Option<&'a AtomicU64>,
}

impl<R: Read> Read for Source<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.read(out).map_err(|e| {
            let copy = io::Error::other(e.to_string());
            *self.problem = Some(e);
            copy
        })?;
        if let Some(read) = self.read {
            read.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(n)
    }
}

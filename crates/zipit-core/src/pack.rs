//! The packing pipeline: one thread reads, many compress, one writes in order.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};

use crate::builder::{BlockBuilder, RawBlock, table_memory};
use crate::codec::{PackedBlock, compress_block, store_block, workers_for};
use crate::format::{
    BlockInfo, ChunkRef, Entry, EntryKind, Index, looks_like_archive, write_header, write_index,
};
use crate::names::another_name;
use crate::scan::{ItemKind, Scan, scan};
use crate::{Error, Mode, Progress, Result, Skipped, winfs};

#[derive(Clone, Debug)]
pub struct PackOptions {
    pub mode: Mode,
    pub threads: usize,
    pub memory_limit: u64,
    pub overwrite: bool,
}

impl PackOptions {
    /// Every core, at most half of the memory, and no overwriting.
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            threads: crate::all_cores(),
            memory_limit: winfs::total_ram() / 2,
            overwrite: false,
        }
    }
}

#[derive(Debug)]
pub struct PackReport {
    /// The archive. Not the one that was asked for if that one would have been replaced by
    /// an incomplete one.
    pub path: PathBuf,
    pub files: u64,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    pub skipped: Vec<Skipped>,
}

/// Packs `inputs` into a new archive at `out`.
///
/// The archive appears under its final name only once it is complete. Files that can't
/// be read are left out and listed in the report. Such an archive replaces no other one,
/// because that may hold the only copy; it gets another name.
pub fn pack(
    inputs: &[PathBuf],
    out: &Path,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<PackReport> {
    if inputs.is_empty() {
        return Err(Error::NothingToPack);
    }
    if out.is_dir() || (out.exists() && !opts.overwrite) {
        return Err(Error::OutputExists(out.to_path_buf()));
    }
    let part_path = part_path(out);
    let scan = scan(inputs, &[out.to_path_buf(), part_path.clone()], progress)?;
    // It would be replaced without being packed. An older archive in one of the folders
    // may be: it is what `overwrite` is for.
    let is_input = |path: &PathBuf| inputs.contains(path) || !looks_like_archive(path);
    if out.exists() && scan.excluded.iter().any(is_input) {
        return Err(Error::OutputIsInput(out.to_path_buf()));
    }

    let io_error = |source| Error::Io { path: out.to_path_buf(), source };
    let (part, file) = PartFile::create(part_path).map_err(io_error)?;
    let folder = std::path::absolute(out).map_err(io_error)?;
    let folder = folder.parent().unwrap_or(&folder);
    let io_error = |source| io_error(source).or_gone(folder, out);
    let mut file = BufWriter::with_capacity(1 << 20, file);
    write_header(&mut file).map_err(io_error)?;

    let total = scan.total_bytes;
    let Packed { blocks, chunks, entries, skipped, unreadable } =
        run_pipeline(scan, &mut file, opts, progress)
            .map_err(|e| e.at(out).or_gone(folder, out))?;
    let index_offset = blocks.last().map_or(16, |b| b.offset + u64::from(b.packed_len));
    let index = Index { blocks, chunks, entries };
    write_index(&mut file, &index, index_offset).map_err(io_error)?;
    let file = file.into_inner().map_err(|e| io_error(e.into_error()))?;
    file.sync_all().map_err(io_error)?;
    let packed_bytes = file.metadata().map_err(io_error)?.len();
    drop(file);

    let keep_old = unreadable && opts.overwrite && out.exists();
    let path = if keep_old { another_name(out) } else { out.to_path_buf() };
    part.rename_to(&path, opts.overwrite).map_err(|e| e.or_gone(folder, out))?;
    progress.update(total, total, packed_bytes);

    let sizes = index.entries.iter().filter_map(|e| match e.kind {
        EntryKind::File { size, .. } => Some(size),
        _ => None,
    });
    let (files, raw_bytes) = sizes.fold((0, 0), |(n, sum), size| (n + 1, sum + size));
    Ok(PackReport { path, files, raw_bytes, packed_bytes, skipped })
}

fn part_path(out: &Path) -> PathBuf {
    let mut name = OsString::from(out);
    name.push(".zipit-part");
    name.into()
}

/// The unfinished archive. Dropping it deletes the file.
struct PartFile(Option<PathBuf>);

impl PartFile {
    /// Replaces what a crashed run may have left, but not a file another zipit is writing.
    fn create(path: PathBuf) -> io::Result<(Self, File)> {
        use std::os::windows::fs::OpenOptionsExt;
        let file =
            File::options().write(true).create(true).truncate(true).share_mode(0).open(&path)?;
        Ok((Self(Some(path)), file))
    }

    /// Gives the finished archive its name. If that fails, it is kept as it is, because
    /// making it may have taken hours.
    fn rename_to(mut self, out: &Path, overwrite: bool) -> Result<()> {
        let Some(part) = self.0.take() else { return Ok(()) };
        let rename = || {
            if overwrite && out.exists() {
                winfs::replace(&part, out)
            } else {
                winfs::rename_new(&part, out)
            }
        };
        winfs::patiently(Duration::from_secs(5), rename).map_err(|e| {
            let problem = format!(
                "the archive is complete, but could not be renamed to {}: {e}",
                out.display()
            );
            Error::Io { path: part, source: io::Error::new(e.kind(), problem) }
        })
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            // Nothing more can be done if this fails; the name shows it is unfinished.
            let _ = fs::remove_file(path);
        }
    }
}

struct Packed {
    blocks: Vec<BlockInfo>,
    chunks: Vec<ChunkRef>,
    entries: Vec<Entry>,
    skipped: Vec<Skipped>,
    unreadable: bool,
}

struct Job {
    block: RawBlock,
    /// How much of the input had been read when this block was full.
    read: u64,
    /// How much of that was read since the block before.
    share: u64,
}

/// Asked regularly during long work; returning true cancels it.
type Stop<'a> = &'a dyn Fn() -> bool;

struct Done {
    id: u32,
    read: u64,
    packed: Result<PackedBlock>,
}

fn run_pipeline(
    scan: Scan,
    file: &mut (impl Write + Send),
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Packed> {
    let total = scan.total_bytes;
    let for_blocks = opts.memory_limit.saturating_sub(table_memory(total));
    let workers = workers_for(opts.mode, opts.threads, for_blocks);
    let failed = AtomicBool::new(false);
    let stop = || failed.load(Ordering::Relaxed) || progress.cancelled();
    let working = Working { done: AtomicU64::new(0), total, progress };

    let (job_tx, job_rx) = bounded::<Job>(workers);
    let (done_tx, done_rx) = bounded::<Done>(workers);
    // One permit per block in flight. Without them, blocks would pile up in memory
    // behind one that is slow to compress.
    let (permit_tx, permit_rx) = bounded::<()>(2 * workers);
    for _ in 0..2 * workers {
        let _ = permit_tx.send(());
    }

    thread::scope(|s| {
        for _ in 0..workers {
            let worker = thread::Builder::new().name("zipit packer".to_owned());
            let (job_rx, done_tx, stop) = (job_rx.clone(), done_tx.clone(), &stop);
            let working = &working;
            let work = move || {
                for Job { block, read, share } in job_rx {
                    let size = block.data.len() as u64;
                    let (finished, added) = Default::default();
                    let part = Part { working, share, size, finished, added };
                    let compress = || {
                        compress_block(&block.data, opts.mode, &|bytes| {
                            part.add(bytes);
                            stop()
                        })
                    };
                    // A crash in a compressor must not leave the others waiting forever.
                    let packed = catch_unwind(AssertUnwindSafe(compress))
                        .unwrap_or_else(|_| Ok(store_block(&block.data)));
                    part.finish();
                    if done_tx.send(Done { id: block.id, read, packed }).is_err() {
                        break;
                    }
                }
            };
            worker.spawn_scoped(s, work)?;
        }
        drop((job_rx, done_tx));
        let failed = &failed;
        let writer = s.spawn(move || {
            let written = write_blocks(file, done_rx, permit_tx, total, progress);
            if written.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            written
        });
        let read = read_files(scan, opts.mode, job_tx, permit_rx, &stop);
        let written = writer.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        // When writing fails, reading stops too; the writer knows the real reason.
        let blocks = written?;
        Ok(Packed { blocks, ..read? })
    })
}

/// Adds up what all workers have done, including unfinished blocks.
struct Working<'a> {
    done: AtomicU64,
    total: u64,
    progress: &'a dyn Progress,
}

/// One block's part of the work. Its size differs from the block's, because the block
/// lacks what was already in the archive.
struct Part<'a> {
    working: &'a Working<'a>,
    share: u64,
    size: u64,
    /// How many bytes of the block are finished, and how much that added to the work.
    finished: Cell<u64>,
    added: Cell<u64>,
}

impl Part<'_> {
    fn add(&self, bytes: u64) {
        let finished = (self.finished.get() + bytes).min(self.size);
        self.finished.set(finished);
        let part = u128::from(self.share) * u128::from(finished) / u128::from(self.size.max(1));
        self.report(part as u64);
    }

    fn finish(&self) {
        self.report(self.share);
    }

    fn report(&self, part: u64) {
        let new = part.saturating_sub(self.added.replace(part));
        if new > 0 {
            let Working { done, total, progress } = self.working;
            let done = done.fetch_add(new, Ordering::Relaxed) + new;
            progress.working(done.min(*total), *total);
        }
    }
}

fn read_files(
    scan: Scan,
    mode: Mode,
    jobs: Sender<Job>,
    permits: Receiver<()>,
    stop: Stop,
) -> Result<Packed> {
    let read = Cell::new(0);
    let mut before = 0;
    let mut emit = |block: RawBlock| {
        // Either channel closes only when the writer has given up.
        permits.recv().map_err(|_| Error::Cancelled)?;
        if stop() {
            return Err(Error::Cancelled);
        }
        let share = read.get() - std::mem::replace(&mut before, read.get());
        jobs.send(Job { block, read: read.get(), share }).map_err(|_| Error::Cancelled)
    };
    let mut builder = BlockBuilder::new(mode.block_size(), scan.total_bytes);
    let mut entries = Vec::with_capacity(scan.items.len());
    let (mut skipped, mut unreadable) = (scan.skipped, scan.unreadable);
    let mut group = None;
    for item in scan.items {
        if stop() {
            return Err(Error::Cancelled);
        }
        let kind = match item.kind {
            ItemKind::Dir => EntryKind::Dir,
            ItemKind::Link { target, is_dir } => EntryKind::Link { target, is_dir },
            ItemKind::File { kind, .. } => {
                if group.replace(kind).is_some_and(|before| before != kind) {
                    builder.end_group(&mut emit)?;
                }
                let added = match File::open(&item.source) {
                    Ok(file) => {
                        builder.add_file(Counting { file, read: &read, stop }, &mut emit)?
                    }
                    Err(e) => Err(e),
                };
                match added {
                    Ok((size, runs)) => EntryKind::File { size, runs },
                    Err(_) if stop() => return Err(Error::Cancelled),
                    Err(e) => {
                        unreadable = true;
                        skipped.push(Skipped { path: item.source, reason: e.to_string() });
                        continue;
                    }
                }
            }
        };
        entries.push(Entry {
            path: item.stored,
            kind,
            modified_ns: item.modified_ns,
            readonly: item.readonly,
            hidden: item.hidden,
        });
    }
    let chunks = builder.finish(&mut emit)?;
    Ok(Packed { blocks: Vec::new(), chunks, entries, skipped, unreadable })
}

/// Adds up the bytes read from every file, and stops reading when asked to.
struct Counting<'a> {
    file: File,
    read: &'a Cell<u64>,
    stop: Stop<'a>,
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

/// Writes blocks in order of their ids, so the same input always gives the same archive.
fn write_blocks(
    file: &mut impl Write,
    done: Receiver<Done>,
    permits: Sender<()>,
    total: u64,
    progress: &dyn Progress,
) -> Result<Vec<BlockInfo>> {
    let mut blocks: Vec<BlockInfo> = Vec::new();
    let mut waiting = BTreeMap::new();
    let mut offset = 16;
    for Done { id, read, packed } in done {
        waiting.insert(id, (read, packed?));
        while let Some((read, packed)) = waiting.remove(&(blocks.len() as u32)) {
            file.write_all(&packed.data)?;
            let packed_len = packed.data.len() as u32;
            blocks.push(BlockInfo {
                offset,
                packed_len,
                raw_len: packed.raw_len,
                method: packed.method as u8,
                filters: Vec::new(),
                hash: packed.hash,
            });
            offset += u64::from(packed_len);
            // The reader may already have finished and stopped listening.
            let _ = permits.send(());
            progress.update(read.min(total), total, offset);
        }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drive that is full after `left` bytes.
    struct Full {
        left: usize,
    }

    impl Write for Full {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.left =
                self.left.checked_sub(data.len()).ok_or(io::Error::from_raw_os_error(112))?;
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_drive_stops_the_work() {
        let dir = tempfile::tempdir().unwrap();
        let data = zipit_testkit::noise("full", 40_000_000);
        fs::write(dir.path().join("data"), data).unwrap();
        for left in [0, 9_000_000] {
            let scan = scan(&[dir.path().to_path_buf()], &[], &()).unwrap();
            let opts = PackOptions::new(Mode::Fast);
            let result = run_pipeline(scan, &mut Full { left }, &opts, &());
            let Err(Error::Io { source, .. }) = result else { panic!("not an error: {left}") };
            assert_eq!(source.kind(), io::ErrorKind::StorageFull);
        }
    }
}

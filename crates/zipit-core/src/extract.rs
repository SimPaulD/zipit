//! Reading archives: extracting files and checking for damage.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use rayon::prelude::*;

use crate::codec::decompress_block;
use crate::format::{Entry, EntryKind, Index, read_index};
use crate::safe_path::fold_case;
use crate::sink::{Existing, ExtractReport, Sink};
use crate::{Error, Progress, Result, Skipped, winfs};

/// An opened `.zipit` file whose list of contents has been checked.
pub struct Archive {
    path: PathBuf,
    file: File,
    size: u64,
    index: Index,
    web_mark: Option<Vec<u8>>,
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let io_error = |source| Error::Io { path: path.to_path_buf(), source };
        let mut file = File::open(path).map_err(io_error)?;
        let size = file.metadata().map_err(io_error)?.len();
        let index = read_index(&mut file).map_err(|e| e.at(path))?;
        let web_mark = winfs::read_web_mark(path);
        Ok(Self { path: path.to_path_buf(), file, size, index, web_mark })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    /// The size of all files once extracted.
    pub fn total_size(&self) -> u64 {
        self.entries().iter().map(file_size).fold(0, u64::saturating_add)
    }

    fn read_block(&self, block: u32) -> Result<Vec<u8>> {
        let missing = || Error::damaged("a block is missing");
        let block = self.index.blocks.get(block as usize).ok_or_else(missing)?;
        if !block.filters.is_empty() {
            return Err(Error::NewerVersion);
        }
        let mut packed = vec![0; block.packed_len as usize];
        read_exact_at(&self.file, &mut packed, block.offset)
            .map_err(|source| Error::Io { path: self.path.clone(), source })?;
        decompress_block(block.method, &packed, block.raw_len, &block.hash)
    }
}

#[derive(Clone, Debug)]
pub struct ExtractOptions {
    /// Extract only the file or folder with this name in the archive.
    pub only: Option<String>,
    pub existing: Existing,
    pub threads: usize,
    pub memory_limit: u64,
}

impl Default for ExtractOptions {
    /// Everything, on every core, with at most half of the memory, and no overwriting.
    fn default() -> Self {
        Self {
            only: None,
            existing: Existing::Stop,
            threads: crate::all_cores(),
            memory_limit: winfs::total_ram() / 2,
        }
    }
}

/// Extracts into the folder `dest`, which is created if needed.
///
/// Files that are damaged or can't be written are left out and listed in the report.
pub fn extract(
    archive: &Archive,
    dest: &Path,
    opts: &ExtractOptions,
    progress: &dyn Progress,
) -> Result<ExtractReport> {
    let entries = archive.entries();
    let wanted = match &opts.only {
        None => (0..entries.len()).collect(),
        Some(name) => find(entries, name)?,
    };
    let mark = archive.web_mark.clone();
    let sink = Sink::prepare(dest, entries, &wanted, opts.existing, mark, progress)?;
    let files = wanted.into_iter().filter(|&i| sink.wants(i));
    read_files(
        archive,
        files,
        opts.threads,
        opts.memory_limit,
        progress,
        &|piece| match piece.data {
            Ok(data) => sink.write_at(piece.entry, piece.offset, data),
            Err(reason) => {
                sink.fail(piece.entry, reason);
                Ok(())
            }
        },
    )?;
    sink.finish()
}

/// Decompresses everything without writing it, and returns the files that are damaged.
pub fn test_archive(archive: &Archive, progress: &dyn Progress) -> Result<Vec<Skipped>> {
    let ExtractOptions { threads, memory_limit, .. } = ExtractOptions::default();
    let damaged = Mutex::new(BTreeMap::new());
    let files = 0..archive.entries().len();
    read_files(archive, files, threads, memory_limit, progress, &|piece| {
        if let Err(reason) = piece.data {
            let mut damaged = damaged.lock().unwrap_or_else(PoisonError::into_inner);
            damaged.entry(piece.entry).or_insert_with(|| reason.to_owned());
        }
        Ok(())
    })?;
    let damaged = damaged.into_inner().unwrap_or_else(PoisonError::into_inner);
    let name = |i: usize| archive.entries().get(i).map(|e| PathBuf::from(&e.path));
    Ok(damaged
        .into_iter()
        .filter_map(|(i, reason)| Some(Skipped { path: name(i)?, reason }))
        .collect())
}

fn file_size(entry: &Entry) -> u64 {
    match entry.kind {
        EntryKind::File { size, .. } => size,
        _ => 0,
    }
}

/// The entry with this name, and everything inside it if it is a folder.
fn find(entries: &[Entry], name: &str) -> Result<Vec<usize>> {
    let wanted = fold_case(&name.replace('\\', "/"));
    let wanted = wanted.trim_matches('/');
    let is_match = |entry: &Entry| {
        let path = fold_case(&entry.path);
        path.strip_prefix(wanted).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let found: Vec<_> =
        entries.iter().enumerate().filter(|(_, e)| is_match(e)).map(|(i, _)| i).collect();
    if found.is_empty() { Err(Error::NoSuchEntry(name.to_owned())) } else { Ok(found) }
}

/// Part of a file's data, or why it could not be read.
struct Piece<'a> {
    entry: usize,
    offset: u64,
    data: std::result::Result<&'a [u8], &'a str>,
}

/// Decompresses each needed block once and hands its data to every file that uses it.
fn read_files(
    archive: &Archive,
    files: impl Iterator<Item = usize>,
    threads: usize,
    memory_limit: u64,
    progress: &dyn Progress,
    handle: &(dyn Fn(Piece) -> Result<()> + Sync),
) -> Result<()> {
    let index = &archive.index;
    // starts[n] is the total length of the first n chunks.
    let mut starts = Vec::with_capacity(index.chunks.len() + 1);
    starts.push(0u64);
    starts.extend(index.chunks.iter().scan(0, |sum, chunk| {
        *sum += u64::from(chunk.len);
        Some(*sum)
    }));
    let start_of = |chunk: usize| starts.get(chunk).copied().unwrap_or(0);

    let files = files.filter_map(|entry| match &index.entries.get(entry)?.kind {
        EntryKind::File { size, runs } => Some((entry, size, runs)),
        _ => None,
    });
    let mut parts = Vec::new();
    let mut total = 0u64;
    for (entry, size, runs) in files {
        parts.reserve(runs.len());
        total = total.saturating_add(*size);
        let mut offset = 0;
        for run in runs.iter().filter(|run| run.count > 0) {
            let (first, end) = (run.first as usize, run.first as usize + run.count as usize);
            parts.push(Part { entry, chunks: first..end, offset });
            offset += start_of(end) - start_of(first);
        }
    }

    // One worker holds a packed block, its data, and the decompressor's own window.
    let largest = index.blocks.iter().map(|b| u64::from(b.raw_len)).max().unwrap_or(1).max(1);
    let workers = (memory_limit / (3 * largest)).clamp(1, threads.max(1) as u64);
    let writers = rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .build()
        .map_err(|e| Error::from(io::Error::other(e)).at(&archive.path))?;
    let jobs = Mutex::new(Jobs::new(index, parts));
    let done = Mutex::new(0u64);
    let failed = AtomicBool::new(false);
    let work = || -> Result<()> {
        while !failed.load(Ordering::Relaxed) {
            if progress.cancelled() {
                return Err(Error::Cancelled);
            }
            let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(job) = job else { break };
            let block = archive.read_block(job.block).map_err(|e| e.to_string());
            let write = |part: &Part| -> Result<()> {
                if progress.cancelled() {
                    return Err(Error::Cancelled);
                }
                let chunks =
                    part.chunks.start.max(job.chunks.start)..part.chunks.end.min(job.chunks.end);
                let mut offset =
                    part.offset + (start_of(chunks.start) - start_of(part.chunks.start));
                let chunks = index.chunks.get(chunks).unwrap_or_default();
                let mut handled = 0;
                // Neighbours in the block are written in one go.
                for group in chunks.chunk_by(|a, b| a.offset + a.len == b.offset) {
                    let start = group.first().map_or(0, |c| c.offset as usize);
                    let len: usize = group.iter().map(|c| c.len as usize).sum();
                    let data = match &block {
                        Ok(block) => block.get(start..start + len).ok_or("a block is too short"),
                        Err(reason) => Err(reason.as_str()),
                    };
                    handle(Piece { entry: part.entry, offset, data })?;
                    offset += len as u64;
                    handled += len as u64;
                }
                let mut done = done.lock().unwrap_or_else(PoisonError::into_inner);
                *done += handled;
                progress.update(*done, total, archive.size);
                Ok(())
            };
            // Creating files is the slow part, and thousands of them can share a block.
            writers.install(|| job.parts.par_iter().try_for_each(write))?;
        }
        Ok(())
    };
    thread::scope(|s| {
        let work = || work().inspect_err(|_| failed.store(true, Ordering::Relaxed));
        let workers: Vec<_> = (0..workers).map(|_| s.spawn(work)).collect();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        // Collected first, so that every worker is waited for.
        results.collect::<Vec<_>>().into_iter().collect()
    })
}

/// Consecutive chunks of one file, starting at `offset` in it.
#[derive(Clone)]
struct Part {
    entry: usize,
    chunks: Range<usize>,
    offset: u64,
}

/// Limits what a thread holds when a hostile archive has millions of parts in one block.
const PARTS_PER_JOB: usize = 1 << 16;

/// A block to decompress, and every part that overlaps its chunks.
struct Job {
    block: u32,
    chunks: Range<usize>,
    parts: Vec<Part>,
}

/// Goes through the chunks once, in order, and yields the blocks somebody needs.
struct Jobs<'a> {
    index: &'a Index,
    /// The chunks of the current block.
    chunks: Range<usize>,
    /// Not reached yet; the next one is at the end.
    waiting: Vec<Part>,
    /// Those that need the current block.
    active: Vec<Part>,
    /// How many of these are in a job already.
    handed_out: usize,
}

impl<'a> Jobs<'a> {
    fn new(index: &'a Index, mut parts: Vec<Part>) -> Self {
        parts.sort_unstable_by_key(|part| std::cmp::Reverse(part.chunks.start));
        Self { index, chunks: 0..0, waiting: parts, active: Vec::new(), handed_out: 0 }
    }
}

impl Iterator for Jobs<'_> {
    type Item = Job;

    fn next(&mut self) -> Option<Job> {
        loop {
            let left = self.active.get(self.handed_out..)?;
            if !left.is_empty() {
                let parts = left[..left.len().min(PARTS_PER_JOB)].to_vec();
                self.handed_out += parts.len();
                let block = self.index.chunks.get(self.chunks.start)?.block;
                return Some(Job { block, chunks: self.chunks.clone(), parts });
            }
            let start = self.chunks.end;
            self.active.retain(|part| part.chunks.end > start);
            self.handed_out = 0;
            if self.waiting.is_empty() && self.active.is_empty() {
                return None;
            }
            let rest = self.index.chunks.get(start..)?;
            let block = rest.first()?.block;
            let end = start + rest.iter().take_while(|c| c.block == block).count();
            self.chunks = start..end;
            while let Some(part) = self.waiting.pop_if(|part| part.chunks.start < end) {
                self.active.push(part);
            }
        }
    }
}

fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        let n = file.seek_read(buffer, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer = buffer.get_mut(n..).unwrap_or_default();
        offset += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::ChunkRef;
    use crate::{Mode, PackOptions, pack};
    use std::collections::HashSet;
    use std::fs;
    use std::sync::atomic::AtomicU32;
    use std::time::Duration;

    /// 100 small files, which all fit into one block.
    fn one_block(dir: &Path) -> Archive {
        let (src, out) = (dir.join("src"), dir.join("a.zipit"));
        fs::create_dir(&src).unwrap();
        for i in 0..100 {
            fs::write(src.join(i.to_string()), format!("file {i}")).unwrap();
        }
        pack(&[src], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
        let archive = Archive::open(&out).unwrap();
        assert_eq!(archive.index.blocks.len(), 1);
        archive
    }

    #[test]
    fn files_in_one_block_are_shared_among_the_threads() {
        let dir = tempfile::tempdir().unwrap();
        let archive = one_block(dir.path());
        for threads in [1, 4] {
            let used = Mutex::new(HashSet::new());
            read_files(&archive, 0..100, threads, 1 << 30, &(), &|_| {
                thread::sleep(Duration::from_millis(1));
                used.lock().unwrap().insert(thread::current().id());
                Ok(())
            })
            .unwrap();
            let used = used.into_inner().unwrap().len();
            assert!(used <= threads && (used > 1) == (threads > 1), "{used} of {threads}");
        }
    }

    #[test]
    fn cancelling_does_not_wait_for_the_whole_block() {
        #[derive(Default)]
        struct AfterTen(AtomicU32);
        impl Progress for AfterTen {
            fn update(&self, _: u64, _: u64, _: u64) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn cancelled(&self) -> bool {
                self.0.load(Ordering::SeqCst) >= 10
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let archive = one_block(dir.path());
        let handled = AtomicU32::new(0);
        let result = read_files(&archive, 0..100, 2, 1 << 30, &AfterTen::default(), &|_| {
            handled.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(handled.into_inner() < 20);
    }

    /// Otherwise every thread would hold a copy of all the parts of a hostile archive.
    #[test]
    fn a_job_never_has_more_than_a_fixed_number_of_parts() {
        let chunk = |block, len| ChunkRef { block, offset: 0, len };
        let index = Index { chunks: vec![chunk(0, 1), chunk(1, 1)], ..Default::default() };
        let count = 2 * PARTS_PER_JOB + 5;
        let parts = (0..count).map(|entry| Part { entry, chunks: 0..2, offset: 0 }).collect();
        let mut seen = [vec![false; count], vec![false; count]];
        for job in Jobs::new(&index, parts) {
            assert!(job.parts.len() <= PARTS_PER_JOB);
            assert_eq!(job.chunks, job.block as usize..job.block as usize + 1);
            for part in job.parts {
                assert!(!std::mem::replace(&mut seen[job.block as usize][part.entry], true));
            }
        }
        assert!(seen.iter().flatten().all(|&seen| seen));
    }
}

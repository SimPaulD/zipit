//! Reading archives: extracting files and checking for damage.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, RwLock};
use std::thread;

use rayon::prelude::*;

use crate::codec::decompress_block;
use crate::crypt::{Key, Place};
use crate::drain::note::Note;
use crate::drain::steps::{Step, Steps};
use crate::drain::{self, Rest};
use crate::format::{BlockInfo, CUT_SHORT, Entry, EntryKind, FOOTER_LEN, Index, read_index_with};
use crate::other::parts::{Origin, Parts};
use crate::other::{self, Opened, Reader, Run, guarded};
use crate::safe_path::fold_case;
use crate::sink::{Existing, ExtractReport, Sink};
use crate::{Error, Kind, Password, Progress, Result, Skipped, winfs};

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_tuple("Archive").field(&self.path).finish()
    }
}

/// An opened archive of any type.
pub struct Archive {
    path: PathBuf,
    kind: Kind,
    size: u64,
    /// Those of other programs only have entries.
    index: Index,
    left_out: Vec<Skipped>,
    web_mark: Option<Vec<u8>>,
    origin: Origin,
    content: Content,
    /// Whether some files need a password.
    has_lock: bool,
    /// One that was checked.
    password: RwLock<Option<Password>>,
    /// Set if a part of it was extracted and freed.
    pub(crate) rest: Option<Box<(Rest, Note)>>,
}

/// Where a `.zipit` is read from, and what opens its blocks.
pub(crate) type Source<'a> = (&'a Parts, Option<&'a Key>);

enum Content {
    Zipit(Parts, Option<Key>),
    Other(Box<dyn Reader>),
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, None, &())
    }

    /// Some types have no list of their files, so this can take as long as extracting.
    pub fn open_with(
        path: &Path,
        password: Option<&Password>,
        progress: &dyn Progress,
    ) -> Result<Self> {
        let mut parts = Parts::open(path)?;
        match Kind::of_parts(&mut parts).map_err(|e| other::problem(e).at(path))? {
            None => Err(Error::NotAnArchive),
            Some(Kind::Zipit) => Self::open_zipit(path, parts, password),
            Some(kind) => {
                let (size, origin) = (parts.len(), parts.origin());
                let first = parts.path().to_path_buf();
                let opened = guarded(|| other::open(parts, kind, password, progress));
                let opened = opened.map_err(|e| e.at(path))?;
                let size = opened.size.unwrap_or(size);
                let mut archive = Self::new_other(path, kind, size, opened);
                archive.origin = origin;
                archive.rest = drain::rest_of(&archive, &first)?;
                if let Some(password) = password {
                    archive.unlock(password)?;
                }
                Ok(archive)
            }
        }
    }

    /// What is in the same file now. If this one was unlocked, the new one is too.
    pub fn reopen(&self) -> Result<Self> {
        Self::open_with(&self.path, self.password().as_ref(), &())
    }

    /// Only opens a `.zipit`. A program that calls nothing else doesn't contain the readers
    /// for all other types.
    pub fn open_own(path: &Path, password: Option<&Password>) -> Result<Self> {
        let mut parts = Parts::open(path)?;
        match Kind::of_parts(&mut parts).map_err(|e| other::problem(e).at(path))? {
            Some(Kind::Zipit) => Self::open_zipit(path, parts, password),
            _ => Err(Error::NotAnArchive),
        }
    }

    fn open_zipit(path: &Path, mut parts: Parts, password: Option<&Password>) -> Result<Self> {
        let size = parts.len();
        let (next, first) = (parts.next_part(), parts.path().to_path_buf());
        let (index, key) = read_index_with(&mut parts, password).map_err(|e| match (e, next) {
            (Error::Damaged(what), Some(next)) if what == CUT_SHORT => Error::MissingPart(next),
            (Error::Io { source, .. }, _) => other::problem(source).at(path),
            (e, _) => e,
        })?;
        let mut archive = Self {
            path: path.to_path_buf(),
            kind: Kind::Zipit,
            size,
            index,
            left_out: Vec::new(),
            web_mark: winfs::read_web_mark(path),
            origin: parts.origin(),
            has_lock: false,
            password: RwLock::new(password.filter(|_| key.is_some()).cloned()),
            content: Content::Zipit(parts, key),
            rest: None,
        };
        archive.rest = drain::rest_of(&archive, &first)?;
        Ok(archive)
    }

    pub(crate) fn new_other(path: &Path, kind: Kind, size: u64, opened: Opened) -> Self {
        Self {
            path: path.to_path_buf(),
            kind,
            size,
            index: Index { entries: opened.entries, ..Default::default() },
            left_out: opened.left_out,
            web_mark: winfs::read_web_mark(path),
            origin: Origin::default(),
            content: Content::Other(opened.reader),
            has_lock: opened.locked,
            password: RwLock::default(),
            rest: None,
        }
    }

    /// What reads this type, if it is a `T`.
    pub(crate) fn reader<T: Reader>(&self) -> Option<&T> {
        match &self.content {
            Content::Other(reader) => (&**reader as &dyn Any).downcast_ref(),
            Content::Zipit(..) => None,
        }
    }

    /// Where the blocks of a `.zipit` are.
    pub(crate) fn own(&self) -> Option<(Source<'_>, &Index)> {
        match &self.content {
            Content::Zipit(parts, key) => Some(((parts, key.as_ref()), &self.index)),
            Content::Other(_) => None,
        }
    }

    /// What happens in which order if the archive is freed on the way. `None` if that isn't
    /// possible for this type.
    pub(crate) fn steps(&self) -> Result<Option<Steps>> {
        match &self.content {
            Content::Other(reader) => Ok(reader.steps(self.entries())),
            Content::Zipit(parts, _) => {
                let list_at = list_start(parts).map_err(|e| other::problem(e).at(&self.path))?;
                Ok(Some(Steps::of_zipit(&self.index, list_at, parts.len())))
            }
        }
    }

    /// How far it is, if it was extracted with [`drain`](crate::drain) and isn't finished.
    pub fn rest(&self) -> Option<&Rest> {
        self.rest.as_deref().map(|(rest, _)| rest)
    }

    /// Fails if a part of it may be freed.
    pub(crate) fn is_whole(&self) -> Result<()> {
        match self.rest.as_deref() {
            Some((rest, note)) if note.step > 0 => Err(Error::PartlyExtracted(rest.part.clone())),
            _ => Ok(()),
        }
    }

    /// Fails if another program has written to it or replaced it.
    pub(crate) fn same_as_opened(&self) -> Result<()> {
        let now = std::fs::File::open(&self.path).and_then(|file| winfs::FileId::of(&file));
        let same = now.is_ok_and(|now| self.origin.id == Some(now));
        if same { Ok(()) } else { Err(Error::ChangedMeanwhile(self.path.clone())) }
    }

    pub(crate) fn origin(&self) -> &Origin {
        &self.origin
    }

    pub(crate) fn web_mark(&self) -> Option<&[u8]> {
        self.web_mark.as_deref()
    }

    /// The one that was used, if there is one.
    pub(crate) fn password(&self) -> Option<Password> {
        self.password.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// What zipit can't extract, for example special files that only Linux has.
    pub fn left_out(&self) -> &[Skipped] {
        &self.left_out
    }

    /// Whether files can't be extracted before [`unlock`](Self::unlock).
    pub fn locked(&self) -> bool {
        self.has_lock && self.password.read().unwrap_or_else(PoisonError::into_inner).is_none()
    }

    /// Remembers the password until this is dropped, if it is right.
    pub fn unlock(&self, password: &Password) -> Result<()> {
        if let Content::Other(reader) = &self.content
            && self.has_lock
        {
            let check = || match self.rest.as_deref() {
                Some((_, note)) => {
                    let steps = self.steps()?.unwrap_or_default().list;
                    let steps = steps.into_iter().skip(note.step as usize);
                    let files: Vec<_> = steps.flat_map(|step| step.files).collect();
                    reader.check_rest(password, &files)
                }
                None => reader.check(password),
            };
            guarded(check).map_err(|e| e.at(&self.path))?;
            let mut known = self.password.write().unwrap_or_else(PoisonError::into_inner);
            *known = Some(password.clone());
        }
        Ok(())
    }

    /// The file that was opened. If there are several parts, this is any of them.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[Entry] {
        &self.index.entries
    }

    /// The size of all files once extracted.
    pub fn total_size(&self) -> u64 {
        self.entries().iter().filter_map(Entry::file_size).fold(0, u64::saturating_add)
    }

    /// Hands the data that these steps give to `handle`, like `read_files`.
    pub(crate) fn read_steps(
        &self,
        steps: &[Step],
        limits: (usize, u64),
        progress: &dyn Progress,
        handle: &(dyn Fn(Piece) -> Result<()> + Sync),
    ) -> Result<()> {
        let (Some(first), Some(last)) = (steps.first(), steps.last()) else { return Ok(()) };
        match &self.content {
            Content::Zipit(parts, key) => {
                let (source, files) = ((parts, key.as_ref()), 0..self.entries().len());
                let chunks = first.chunks.start..last.chunks.end;
                read_blocks(self, source, files, chunks, limits, progress, handle)
            }
            Content::Other(_) => {
                let files = steps.iter().flat_map(|step| step.files.iter().copied());
                self.read_files(files, limits, progress, handle)
            }
        }
    }

    /// Hands the data of these files to `handle`, in any order and from many threads.
    fn read_files(
        &self,
        files: impl Iterator<Item = usize>,
        (threads, memory_limit): (usize, u64),
        progress: &dyn Progress,
        handle: &(dyn Fn(Piece) -> Result<()> + Sync),
    ) -> Result<()> {
        match &self.content {
            Content::Zipit(parts, key) => {
                let source = (parts, key.as_ref());
                let (chunks, limits) = (0..self.index.chunks.len(), (threads, memory_limit));
                read_blocks(self, source, files, chunks, limits, progress, handle)
            }
            Content::Other(reader) => {
                let password = self.password.read().unwrap_or_else(PoisonError::into_inner);
                let limits = (threads, memory_limit);
                Run::new(self.entries(), limits, password.as_ref(), self.size, progress, handle)
                    .read(&**reader, files)
            }
        }
    }

    fn read_block(&self, source: Source, number: u32) -> Result<Vec<u8>> {
        let (block, packed) = self.packed_block(source, number)?;
        unpack_block(block, &packed)
    }

    /// As it is in the archive, but without the encryption.
    pub(crate) fn packed_block(
        &self,
        (parts, key): Source,
        number: u32,
    ) -> Result<(&BlockInfo, Vec<u8>)> {
        let missing = || Error::damaged("a block is missing");
        let block = self.index.blocks.get(number as usize).ok_or_else(missing)?;
        let mut packed = vec![0; block.packed_len as usize];
        read_exact_at(parts, &mut packed, block.offset)
            .map_err(|e| other::problem(e).at(&self.path))?;
        if let Some(key) = key
            && !key.open(Place::Block(number.into()), &mut packed)
        {
            return Err(Error::damaged("a block was changed"));
        }
        Ok((block, packed))
    }
}

pub(crate) fn unpack_block(block: &BlockInfo, packed: &[u8]) -> Result<Vec<u8>> {
    if !block.filters.is_empty() {
        return Err(Error::NewerVersion);
    }
    decompress_block(block.method, packed, block.raw_len, &block.hash)
}

#[derive(Clone, Debug)]
pub struct ExtractOptions {
    /// Extract only the files and folders with these names in the archive, if there are any.
    pub only: Vec<String>,
    /// Leave out the top folder of every name, for archives with a
    /// [double folder](crate::names::has_double_folder).
    pub without_top: bool,
    pub existing: Existing,
    pub threads: usize,
    pub memory_limit: u64,
}

impl Default for ExtractOptions {
    /// Everything, on every core, with at most half of the memory, and no overwriting.
    fn default() -> Self {
        Self {
            only: Vec::new(),
            without_top: false,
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
    archive.is_whole()?;
    if archive.locked() {
        return Err(Error::PasswordNeeded);
    }
    let entries = archive.entries();
    let only = Only::new(&opts.only, entries);
    let wanted = only.find(entries)?;
    let mark = archive.web_mark.clone();
    let sink =
        Sink::prepare(dest, entries, &wanted, opts.without_top, opts.existing, mark, progress)?;
    let files = wanted.into_iter().filter(|&i| sink.wants(i));
    let limits = (opts.threads, opts.memory_limit);
    archive.read_files(files, limits, progress, &|piece| match piece.data {
        Ok(data) => sink.write_at(piece.entry, piece.offset, data),
        Err(reason) => {
            sink.fail(piece.entry, reason);
            Ok(())
        }
    })?;
    let mut report = sink.finish()?;
    let left_out = archive.left_out.iter().filter(|item| only.covers(&item.path.to_string_lossy()));
    report.skipped.extend(left_out.cloned());
    Ok(report)
}

/// Decompresses everything without writing it, and returns the files that are damaged or
/// can't be extracted.
pub fn test_archive(archive: &Archive, progress: &dyn Progress) -> Result<Vec<Skipped>> {
    archive.is_whole()?;
    if archive.locked() {
        return Err(Error::PasswordNeeded);
    }
    let ExtractOptions { threads, memory_limit, .. } = ExtractOptions::default();
    let damaged = Mutex::new(BTreeMap::new());
    let files = 0..archive.entries().len();
    archive.read_files(files, (threads, memory_limit), progress, &|piece| {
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
        .chain(archive.left_out.iter().cloned())
        .collect())
}

/// The names that were asked for, each in a form that can be compared, and as it was given.
///
/// On Linux, `README` and `readme` are two files. So a name in another case counts only if there
/// is nothing with exactly this name.
pub(crate) struct Only<'a> {
    exact: HashMap<String, &'a str>,
    folded: HashMap<String, &'a str>,
    names: &'a [String],
}

impl<'a> Only<'a> {
    pub fn new(names: &'a [String], entries: &[Entry]) -> Self {
        let normal = |name: &String| name.replace('\\', "/").trim_matches('/').to_owned();
        let mut exact: HashMap<_, _> = names.iter().map(|name| (normal(name), &**name)).collect();
        let mut there = HashSet::new();
        for entry in entries.iter().filter(|_| !names.is_empty()) {
            there.extend(ends(&entry.path).filter(|path| exact.contains_key(*path)));
        }
        let missing = exact.extract_if(|name, _| !there.contains(&**name));
        let folded = missing.map(|(name, given)| (fold_case(&name), given)).collect();
        Self { exact, folded, names }
    }

    /// Whether this file or a folder it is in was asked for.
    fn covers(&self, path: &str) -> bool {
        self.names.is_empty() || !self.names_of(path).is_empty()
    }

    fn names_of(&self, path: &str) -> Vec<&'a str> {
        let mut names: Vec<_> = ends(path).filter_map(|path| self.exact.get(path)).collect();
        let folded = if self.folded.is_empty() { String::new() } else { fold_case(path) };
        names.extend(ends(&folded).filter_map(|path| self.folded.get(path)));
        names.into_iter().copied().collect()
    }

    /// Fails if there is nothing with one of the names.
    pub fn find(&self, entries: &[Entry]) -> Result<Vec<usize>> {
        if self.names.is_empty() {
            return Ok((0..entries.len()).collect());
        }
        let mut missing: HashSet<&str> =
            self.exact.values().chain(self.folded.values()).copied().collect();
        let mut found = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let names = self.names_of(&entry.path);
            if !names.is_empty() {
                found.push(i);
            }
            for name in names {
                missing.remove(name);
            }
        }
        match self.names.iter().find(|name| missing.contains(&***name)) {
            Some(name) => Err(Error::NoSuchEntry(name.clone())),
            None => Ok(found),
        }
    }
}

/// A path and all folders it is in.
fn ends(path: &str) -> impl Iterator<Item = &str> {
    let folders = path.match_indices('/').map(|(end, _)| end);
    folders.chain([path.len()]).filter_map(|end| path.get(..end))
}

/// Part of a file's data, or why it could not be read.
pub(crate) struct Piece<'a> {
    pub entry: usize,
    pub offset: u64,
    pub data: std::result::Result<&'a [u8], &'a str>,
}

/// Where the list of files of a `.zipit` begins.
fn list_start(parts: &Parts) -> io::Result<u64> {
    let mut at = [0; 8];
    read_exact_at(parts, &mut at, parts.len().saturating_sub(FOOTER_LEN))?;
    Ok(u64::from_le_bytes(at))
}

/// Decompresses each needed block once and hands its data to every file that uses it. Leaves
/// out what isn't in these chunks, which have to begin and end with a block.
fn read_blocks(
    archive: &Archive,
    source: Source,
    files: impl Iterator<Item = usize>,
    only: Range<usize>,
    (threads, memory_limit): (usize, u64),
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
            if first < only.end && end > only.start {
                parts.push(Part { entry, chunks: first..end, offset });
            }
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
    let jobs = Mutex::new(Jobs::new(index, only, parts));
    let done = Mutex::new(0u64);
    let failed = AtomicBool::new(false);
    let work = || -> Result<()> {
        while !failed.load(Ordering::Relaxed) {
            if progress.cancelled() {
                return Err(Error::Cancelled);
            }
            let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(job) = job else { break };
            let block = archive.read_block(source, job.block).map_err(|e| e.to_string());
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
    /// Behind the last chunk to look at.
    end: usize,
    /// Not reached yet; the next one is at the end.
    waiting: Vec<Part>,
    /// Those that need the current block.
    active: Vec<Part>,
    /// How many of these are in a job already.
    handed_out: usize,
}

impl<'a> Jobs<'a> {
    fn new(index: &'a Index, only: Range<usize>, mut parts: Vec<Part>) -> Self {
        parts.sort_unstable_by_key(|part| std::cmp::Reverse(part.chunks.start));
        let (chunks, end) = (only.start..only.start, only.end.min(index.chunks.len()));
        Self { index, chunks, end, waiting: parts, active: Vec::new(), handed_out: 0 }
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
            if start >= self.end {
                // Whoever asks again must not get the last block again.
                self.active.clear();
                self.waiting.clear();
            }
            if self.waiting.is_empty() && self.active.is_empty() {
                return None;
            }
            let rest = self.index.chunks.get(start..self.end)?;
            let block = rest.first()?.block;
            let end = start + rest.iter().take_while(|c| c.block == block).count();
            self.chunks = start..end;
            while let Some(part) = self.waiting.pop_if(|part| part.chunks.start < end) {
                self.active.push(part);
            }
        }
    }
}

fn read_exact_at(parts: &Parts, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        let n = parts.read_at(buffer, offset)?;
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

    /// Many archives only list files, not the folders they are in.
    #[test]
    fn names_of_folders_that_are_not_in_the_list() {
        let entries = ["data/x/1", "data/y", "z"].map(|path| Entry {
            path: path.to_owned(),
            kind: crate::format::EntryKind::Dir,
            modified_ns: 0,
            readonly: false,
            hidden: false,
        });
        let find = |names: &[&str]| {
            let names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
            Only::new(&names, &entries).find(&entries).map_err(|e| e.to_string())
        };
        assert_eq!(find(&[]), Ok(vec![0, 1, 2]));
        assert_eq!(find(&["DATA/x"]), Ok(vec![0]));
        assert_eq!(find(&["data", "data/x", "data/x/1"]), Ok(vec![0, 1]));
        assert!(find(&["data", "dat"]).unwrap_err().contains("dat"));
        // Only if there is nothing with exactly this name does the case not matter.
        let entries =
            ["a/1", "A/1", "A/2"].map(|path| Entry { path: path.into(), ..entries[0].clone() });
        let find = |name: &str| Only::new(&[name.to_owned()], &entries).find(&entries).unwrap();
        assert_eq!([find("a"), find("A"), find("a/2")], [vec![0], vec![1, 2], vec![2]]);
    }

    #[test]
    fn files_in_one_block_are_shared_among_the_threads() {
        let dir = tempfile::tempdir().unwrap();
        let archive = one_block(dir.path());
        for threads in [1, 4] {
            let used = Mutex::new(HashSet::new());
            archive
                .read_files(0..100, (threads, 1 << 30), &(), &|_| {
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
        let result = archive.read_files(0..100, (2, 1 << 30), &AfterTen::default(), &|_| {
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
        for job in Jobs::new(&index, 0..index.chunks.len(), parts) {
            assert!(job.parts.len() <= PARTS_PER_JOB);
            assert_eq!(job.chunks, job.block as usize..job.block as usize + 1);
            for part in job.parts {
                assert!(!std::mem::replace(&mut seen[job.block as usize][part.entry], true));
            }
        }
        assert!(seen.iter().flatten().all(|&seen| seen));
    }
}

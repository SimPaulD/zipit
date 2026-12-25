//! `.tar`, also compressed, and files that are only compressed.
//!
//! None of them has a list of its content. They are read once from start to end to find
//! out the names and sizes, and again for the data.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::time::SystemTime;

use bzip2::read::MultiBzDecoder;
use flate2::bufread::GzDecoder;
use lz4_flex::frame::FrameDecoder;
use lzma_rust2::{LzipReader, LzmaReader, XzReader};

use super::old::Unix;
use super::parts::Parts;
use super::{
    CUT, Kind, List, NO_DATE, NO_END, NO_ORIGINAL, NOT_ON_WINDOWS, NOT_READABLE_YET, Opened,
    Password, Reader, Run, TAR_HEADER, fill, memory_limit, problem, tidy,
};
use crate::drain::steps::{Step, Steps};
use crate::format::{Entry, EntryKind};
use crate::other::size_in;
use crate::{Error, Progress, Result, winfs};

pub(crate) fn open(parts: Parts, kind: Kind, progress: &dyn Progress) -> Result<Opened> {
    open_as(parts, kind, false, progress)
}

/// `is_tar` means that this must be one, even if it is empty.
pub(crate) fn open_as(
    parts: Parts,
    kind: Kind,
    is_tar: bool,
    progress: &dyn Progress,
) -> Result<Opened> {
    if kind == Kind::Tar {
        let budget = Rc::new(Cell::new(0));
        let mut archive =
            tar::Archive::new(Limited { inner: parts.clone(), budget: budget.clone() });
        let entries = archive.entries_with_seek().map_err(problem)?;
        let (list, layout) = list(entries, Some(parts.len()), &budget, &parts, progress)?;
        return Ok(opened(list, TarReader { parts, kind, layout }));
    }
    let mut data = decompressed(&parts, kind, memory_limit(), progress, true)?;
    let mut start = vec![0; TAR_HEADER];
    let len = fill(&mut data, &mut start).map_err(problem)?;
    start.truncate(len);
    if !is_tar && !super::is_tar(&start) {
        let size = len as u64 + io::copy(&mut data, &mut io::sink()).map_err(problem)?;
        let mut list = List::new();
        list.add(single_file(&parts, size))?;
        return Ok(opened(list, Single { parts, kind }));
    }
    let budget = Rc::new(Cell::new(0));
    let mut archive =
        tar::Archive::new(Limited { inner: start.chain(&mut data), budget: budget.clone() });
    let (mut list, layout) =
        list(archive.entries().map_err(problem)?, None, &budget, &parts, progress)?;
    drop(archive);
    // The checksum at the end is about everything.
    if list.left_out.last().is_none_or(|last| last.reason != CUT)
        && let Err(e) = io::copy(&mut data, &mut io::sink())
    {
        match problem(e) {
            Error::Damaged(_) => list.leave_out(parts.name(), CUT)?,
            e => return Err(e),
        }
    }
    drop(data);
    Ok(opened(list, TarReader { parts, kind, layout }))
}

fn opened(list: List, reader: impl Reader + 'static) -> Opened {
    let reader = Box::new(reader);
    Opened { size: None, entries: list.entries, left_out: list.left_out, locked: false, reader }
}

/// `notes.txt` in `notes.txt.gz`.
fn single_file(parts: &Parts, size: u64) -> Entry {
    let modified = parts.modified().and_then(|date| {
        let since = date.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        i64::try_from(since.as_nanos()).ok()
    });
    Entry {
        path: parts.stem(),
        kind: EntryKind::File { size, runs: Vec::new() },
        modified_ns: modified.unwrap_or(NO_DATE),
        readonly: false,
        hidden: false,
    }
}

/// The number of a file's header in the archive, and an entry that gets its data. Hard
/// links make several entries for one header.
type Files = Vec<(usize, usize)>;

/// Where everything is.
pub(crate) struct Layout {
    files: Files,
    /// By the number of a header, where its data is.
    data: HashMap<usize, Range<u64>>,
    /// By entry.
    pub places: Vec<Place>,
    /// Headers that aren't about an entry, but about the archive or its top folder.
    pub nameless: Vec<u64>,
}

#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub header: u64,
    /// The header that has the data in front of it, if it is a file. For a hard link, that is
    /// another one.
    pub source: Option<u64>,
}

/// `len` is the size of the tar itself, if it is known.
fn list<R: Read>(
    entries: tar::Entries<R>,
    len: Option<u64>,
    budget: &Cell<u64>,
    parts: &Parts,
    progress: &dyn Progress,
) -> Result<(List, Layout)> {
    /// Most bytes that may describe a single file.
    const LONGEST_HEADER: u64 = 16 << 20;
    /// Its number, and where it is.
    type Header = (usize, u64);
    let mut list = List::new();
    // By name, the number of its header and its entry.
    let mut by_name: HashMap<String, (Option<Header>, usize)> = HashMap::new();
    // For each entry, its header and the one with its data.
    let mut sources: Vec<(u64, Option<Header>)> = Vec::new();
    let mut nameless = Vec::new();
    let mut data = HashMap::new();
    let (mut long_name, mut long_link) = (None, None);
    let (mut end, mut is_cut) = (0, false);
    budget.set(LONGEST_HEADER);
    for (number, item) in entries.enumerate() {
        crate::go_on(progress)?;
        let mut item = match item.map_err(problem) {
            Ok(item) => item,
            // What came before may be fine.
            Err(Error::Damaged(_)) if number > 0 => {
                is_cut = true;
                break;
            }
            Err(e) => return Err(e),
        };
        // The library reads past the data to find the next header.
        let stored = item.header().entry_size().unwrap_or(0).max(item.size());
        budget.set(stored.saturating_add(LONGEST_HEADER));
        end = item.raw_file_position().saturating_add(stored);

        let kind = item.header().entry_type();
        // The library does this itself, but only after the usual marks.
        if kind.is_gnu_longname() || kind.is_gnu_longlink() {
            let mut name = Vec::new();
            let result = item.by_ref().take(LONGEST_HEADER).read_to_end(&mut name);
            if let Err(e) = result.map_err(problem) {
                match e {
                    Error::Damaged(_) => is_cut = true,
                    e => return Err(e),
                }
                break;
            }
            name.truncate(name.iter().position(|&byte| byte == 0).unwrap_or(name.len()));
            *(if kind.is_gnu_longname() { &mut long_name } else { &mut long_link }) = Some(name);
            continue;
        }
        let name = text(&long_name.take().unwrap_or_else(|| name_of(&item)));
        let (path, is_folder) = (tidy(&name), name.ends_with('/'));
        let link = long_link.take().or_else(|| Some(item.link_name_bytes()?.into_owned()));
        let link = link.map(|name| text(&name)).unwrap_or_default();
        let details = Details::of(&mut item);
        let header = item.raw_header_position();
        if kind.is_pax_global_extensions() || path.is_empty() {
            nameless.push(header);
            continue;
        }
        let mut source = Some((number, header));
        let (is_plain, file_at) = (!kind.is_gnu_sparse(), item.raw_file_position());
        let kind = if kind.is_dir() || (kind.is_file() && is_folder) {
            EntryKind::Dir
        } else if details.is_sparse {
            list.leave_out(&path, NOT_READABLE_YET)?;
            continue;
        } else if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            // One with holes has more headers, and isn't as long as its size.
            if is_plain && item.size() > 0 {
                data.insert(number, file_at..file_at.saturating_add(item.size()));
            }
            EntryKind::File { size: item.size(), runs: Vec::new() }
        } else if kind.is_symlink() {
            EntryKind::Link { target: link, is_dir: false }
        } else if kind.is_hard_link() {
            let original = by_name.get(&tidy(&link));
            let size = original.and_then(|&(_, entry)| list.entries.get(entry)?.file_size());
            let Some(size) = size else {
                list.leave_out(&path, NO_ORIGINAL)?;
                continue;
            };
            source = original.and_then(|&(source, _)| source);
            EntryKind::File { size, runs: Vec::new() }
        } else {
            list.leave_out(&path, NOT_ON_WINDOWS)?;
            continue;
        };
        let is_file = matches!(kind, EntryKind::File { .. });
        let modified_ns = details.modified_ns;
        let entry = Entry { path, kind, modified_ns, readonly: false, hidden: false };
        // Adding a file again is how `tar` replaces it.
        let at = match by_name.get(&entry.path) {
            Some(&(_, old)) => {
                list.entries[old] = entry.clone();
                old
            }
            None => {
                sources.push((header, None));
                list.add(entry.clone())?
            }
        };
        sources[at] = (header, source.filter(|_| is_file));
        by_name.insert(entry.path, (source, at));
    }
    if is_cut || len.is_some_and(|len| end > len) {
        list.leave_out(parts.name(), CUT)?;
    }
    list.find_link_types();
    let numbers = sources.iter().enumerate();
    let mut files: Files =
        numbers.filter_map(|(at, (_, source))| Some((source.as_ref()?.0, at))).collect();
    files.sort_unstable();
    let place =
        |(header, source): (u64, Option<Header>)| Place { header, source: source.map(|s| s.1) };
    let places = sources.into_iter().map(place).collect();
    Ok((list, Layout { files, data, places, nameless }))
}

fn name_of<R: Read>(item: &tar::Entry<R>) -> Vec<u8> {
    let (name, header) = (item.path_bytes(), item.header());
    // The library ignores the start of the name if the version after the mark is odd.
    let raw = header.as_bytes();
    let start = raw[345..500].split(|&byte| byte == 0).next().unwrap_or_default();
    if header.as_ustar().is_none() && raw[257..263] == *b"ustar\0" && !start.is_empty() {
        return [start, b"/", &name].concat();
    }
    name.into_owned()
}

struct Details {
    modified_ns: i64,
    /// Files with holes, in the way newer versions of `tar` store them.
    is_sparse: bool,
}

impl Details {
    fn of<R: Read>(item: &mut tar::Entry<R>) -> Self {
        let mut details = Self {
            modified_ns: item.header().mtime().map_or(NO_DATE, |seconds| {
                i64::try_from(seconds).ok().and_then(|s| s.checked_mul(BILLION)).unwrap_or(NO_DATE)
            }),
            is_sparse: false,
        };
        for record in item.pax_extensions().ok().flatten().into_iter().flatten().flatten() {
            match record.key() {
                Ok("mtime") => {
                    let date = record.value().ok().and_then(nanoseconds);
                    details.modified_ns = date.unwrap_or(details.modified_ns);
                }
                Ok(key) if key.starts_with("GNU.sparse.") => details.is_sparse = true,
                _ => {}
            }
        }
        details
    }
}

const BILLION: i64 = 1_000_000_000;

/// Reads a number of seconds such as `-12.5`.
fn nanoseconds(seconds: &str) -> Option<i64> {
    let (whole, part) = seconds.split_once('.').unwrap_or((seconds, ""));
    let digits: String = part.chars().chain(std::iter::repeat('0')).take(9).collect();
    let part: i64 = digits.parse().ok()?;
    let part = if whole.starts_with('-') { -part } else { part };
    whole.parse::<i64>().ok()?.checked_mul(BILLION)?.checked_add(part)
}

pub(crate) fn text(bytes: &[u8]) -> String {
    str::from_utf8(bytes).map_or_else(|_| winfs::from_oem(bytes), str::to_owned)
}

pub(crate) struct TarReader {
    pub parts: Parts,
    pub kind: Kind,
    pub layout: Layout,
}

impl Reader for TarReader {
    fn check(&self, _: &Password) -> Result<()> {
        Ok(())
    }

    /// The headers stay, because the list of files is read from them.
    fn steps(&self, entries: &[Entry]) -> Option<Steps> {
        if self.kind != Kind::Tar {
            return None;
        }
        let same_header = |a: &(usize, usize), b: &(usize, usize)| a.0 == b.0;
        let len = self.parts.len();
        let step = |group: &[(usize, usize)]| {
            let data = self.layout.data.get(&group[0].0);
            Step {
                files: group.iter().map(|&(_, entry)| entry).collect(),
                needs: data.map(|r| r.start.min(len)..r.end.min(len)).into_iter().collect(),
                writes: group.iter().map(|&(_, entry)| size_in(entries, entry)).sum(),
                ..Step::default()
            }
        };
        let list = self.layout.files.chunk_by(same_header).map(step).collect();
        Some(Steps { list, keep: Vec::new() })
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let limit = run.memory_limit;
        if self.kind == Kind::Tar {
            let mut archive = tar::Archive::new(self.parts.clone());
            return self.deliver(archive.entries_with_seek().map_err(problem)?, wanted, run);
        }
        let data = decompressed(&self.parts, self.kind, limit, run.progress, false)?;
        self.deliver(tar::Archive::new(data).entries().map_err(problem)?, wanted, run)
    }
}

impl TarReader {
    fn deliver<R: Read>(
        &self,
        entries: tar::Entries<R>,
        wanted: &[usize],
        run: &Run,
    ) -> Result<()> {
        let mut wanted = wanted.to_vec();
        wanted.sort_unstable();
        let files =
            self.layout.files.iter().filter(|(_, entry)| wanted.binary_search(entry).is_ok());
        let mut files = files.copied().collect::<Vec<_>>().into_iter().peekable();
        for (number, item) in entries.enumerate() {
            let Some(&(next, _)) = files.peek() else { break };
            let mut item = item.map_err(problem)?;
            if number == next {
                let group = std::iter::from_fn(|| files.next_if(|&(n, _)| n == number));
                let entries: Vec<_> = group.map(|(_, entry)| entry).collect();
                run.deliver(&entries, &mut item)?;
            }
        }
        Ok(())
    }
}

/// One file without a name or size.
struct Single {
    parts: Parts,
    kind: Kind,
}

impl Reader for Single {
    fn check(&self, _: &Password) -> Result<()> {
        Ok(())
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let mut data = decompressed(&self.parts, self.kind, run.memory_limit, run.progress, false)?;
        if wanted.is_empty() { Ok(()) } else { run.deliver(&[0], &mut data) }
    }
}

/// The content of a compressed file from its start. Reading it stops when `progress` is
/// cancelled, and reports how far it is if `counts` is set.
pub(crate) fn decompressed<'a>(
    parts: &Parts,
    kind: Kind,
    memory: u64,
    progress: &'a dyn Progress,
    counts: bool,
) -> Result<Decompressed<'a>> {
    let position = Rc::new(Cell::new(0));
    let source = Counted { inner: parts.clone(), position: position.clone() };
    let decoder: Box<dyn Read> = match kind {
        Kind::Gz => Box::new(Gz(Some(GzDecoder::new(BufReader::new(source))))),
        Kind::Bz2 => Box::new(MultiBzDecoder::new(source)),
        Kind::Xz => {
            let limit = u32::try_from(memory / 1024).unwrap_or(u32::MAX - 1);
            Box::new(XzReader::new_mem_limit(source, true, limit))
        }
        Kind::Zst => {
            let mut decoder = zstd::Decoder::new(source).map_err(problem)?;
            decoder.window_log_max(memory.max(1).ilog2().clamp(10, 31)).map_err(problem)?;
            Box::new(decoder)
        }
        // This needs less than 9 MB, and the next two at most 16 MB and 512 MB.
        Kind::Lz4 => Box::new(Lz4::new(source)),
        Kind::Br => Box::new(Br::new(source)),
        Kind::Lzma => {
            let limit = u32::try_from(memory / 1024).unwrap_or(u32::MAX - 1);
            let source = BufReader::new(source);
            Box::new(LzmaReader::new_mem_limit(source, limit, None).map_err(problem)?)
        }
        Kind::Lz => Box::new(LzipReader::new(BufReader::new(source))),
        Kind::Z => Box::new(Unix::new(BufReader::new(source)).map_err(problem)?),
        _ => return Err(Error::NotAnArchive),
    };
    Ok(Decompressed { decoder, position, total: parts.len(), progress, counts })
}

/// Unpacks a single compressed file, which checks it, and returns its size.
pub(crate) fn unpacked_size(path: &Path, progress: &dyn Progress) -> Result<u64> {
    let mut parts = Parts::open(path)?;
    let kind = Kind::of_parts(&mut parts).map_err(problem)?.ok_or(Error::NotAnArchive)?;
    let mut data = decompressed(&parts, kind, memory_limit(), progress, true)?;
    io::copy(&mut data, &mut io::sink()).map_err(problem)
}

pub(crate) struct Decompressed<'a> {
    decoder: Box<dyn Read>,
    position: Rc<Cell<u64>>,
    total: u64,
    progress: &'a dyn Progress,
    counts: bool,
}

impl Read for Decompressed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        crate::go_on(self.progress).map_err(io::Error::other)?;
        let n = self.decoder.read(buffer).map_err(|e| {
            // The library for `.zst` has no type for this.
            if e.to_string().contains("too much memory") {
                return io::ErrorKind::OutOfMemory.into();
            }
            e
        })?;
        if self.counts {
            self.progress.update(self.position.get(), self.total, 0);
        }
        Ok(n)
    }
}

struct Counted {
    inner: Parts,
    position: Rc<Cell<u64>>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buffer)?;
        self.position.set(self.position.get() + n as u64);
        Ok(n)
    }
}

/// Goes on with the next file if there are several in a row, and ignores anything else
/// that follows, as `gzip` does.
struct Gz(Option<GzDecoder<BufReader<Counted>>>);

impl Read for Gz {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while let Some(decoder) = &mut self.0 {
            let n = decoder.read(buffer)?;
            if n > 0 || buffer.is_empty() {
                return Ok(n);
            }
            let Some(decoder) = self.0.take() else { break };
            let mut rest = decoder.into_inner();
            let mut start = [0; 2];
            if fill(&mut rest, &mut start)? == 2 && start == [0x1f, 0x8b] {
                rest.seek_relative(-2)?;
                self.0 = Some(GzDecoder::new(rest));
            }
        }
        Ok(0)
    }
}

/// Remembers whether more was wanted after the end.
struct Ending<R> {
    inner: R,
    is_over: bool,
}

impl<R: Read> Read for Ending<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buffer)?;
        self.is_over |= n == 0 && !buffer.is_empty();
        Ok(n)
    }
}

type Lz4Source = Ending<BufReader<Counted>>;

/// Goes on with the next frame if there are several in a row. The library takes a missing
/// end for a good one.
struct Lz4 {
    decoder: Option<FrameDecoder<io::Chain<Cursor<[u8; 4]>, Lz4Source>>>,
    /// Between two frames.
    source: Option<Lz4Source>,
    /// The first version of the type has no mark at its end.
    has_end: bool,
}

impl Lz4 {
    const FRAME: u32 = 0x184d_2204;
    const OLD_FRAME: u32 = 0x184c_2102;
    /// Something for other programs. The last 4 bits can be anything.
    const NOTE: u32 = 0x184d_2a50;

    fn new(source: Counted) -> Self {
        let source = Ending { inner: BufReader::new(source), is_over: false };
        Self { decoder: None, source: Some(source), has_end: true }
    }

    /// Returns whether there is another frame.
    fn start(&mut self) -> io::Result<bool> {
        let Some(mut source) = self.source.take() else { return Ok(false) };
        loop {
            let mut mark = [0; 4];
            match fill(&mut source, &mut mark)? {
                0 => return Ok(false),
                4 => {}
                _ => return Err(io::Error::other(Error::damaged(NO_END))),
            }
            match u32::from_le_bytes(mark) {
                found @ (Self::FRAME | Self::OLD_FRAME) => {
                    self.has_end = found == Self::FRAME;
                    self.decoder = Some(FrameDecoder::new(Cursor::new(mark).chain(source)));
                    return Ok(true);
                }
                found if found & !0xf == Self::NOTE => {
                    let mut len = [0; 4];
                    source.read_exact(&mut len)?;
                    let len = u64::from(u32::from_le_bytes(len));
                    if io::copy(&mut source.by_ref().take(len), &mut io::sink())? < len {
                        return Err(io::Error::other(Error::damaged(NO_END)));
                    }
                }
                _ => return Err(io::Error::other("something else follows after its end")),
            }
        }
    }
}

impl Read for Lz4 {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(decoder) = &mut self.decoder else {
                if self.start()? {
                    continue;
                }
                return Ok(0);
            };
            let n = decoder.read(buffer)?;
            if n > 0 || buffer.is_empty() {
                return Ok(n);
            }
            let source = self.decoder.take().map(|decoder| decoder.into_inner().into_inner().1);
            if self.has_end && source.as_ref().is_some_and(|source| source.is_over) {
                return Err(io::Error::other(Error::damaged(NO_END)));
            }
            self.source = source;
        }
    }
}

/// The type has no mark, so this is also where files that only have such a name are found out.
struct Br {
    decoder: brotli_decompressor::Decompressor<Ending<Counted>>,
    is_empty: bool,
}

impl Br {
    fn new(source: Counted) -> Self {
        let source = Ending { inner: source, is_over: false };
        let decoder = brotli_decompressor::Decompressor::new(source, 64 << 10);
        Self { decoder, is_empty: true }
    }

    /// Whether nothing follows after the end. The library notices only what it has read.
    fn is_all(&mut self) -> io::Result<bool> {
        Ok(self.decoder.read(&mut [0]).is_ok() && fill(self.decoder.get_mut(), &mut [0])? == 0)
    }
}

impl Read for Br {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let not_br = || io::Error::other(Error::NotAnArchive);
        match self.decoder.read(buffer) {
            Ok(0) if !buffer.is_empty() && !self.is_all()? => Err(not_br()),
            Ok(n) => {
                self.is_empty &= n == 0;
                Ok(n)
            }
            Err(e) if e.kind() != io::ErrorKind::InvalidData => Err(e),
            Err(_) if self.decoder.get_ref().is_over && !self.is_empty => {
                Err(io::Error::other(Error::damaged(NO_END)))
            }
            Err(_) => Err(not_br()),
        }
    }
}

impl Seek for Counted {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

/// Stops when more is read than expected. Otherwise a tiny file could unpack to a name
/// that fills the memory.
struct Limited<R> {
    inner: R,
    budget: Rc<Cell<u64>>,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buffer)?;
        let left = self.budget.get().checked_sub(n as u64);
        self.budget.set(left.ok_or_else(|| io::Error::other("a name in it is far too long"))?);
        Ok(n)
    }
}

impl<R: Seek> Seek for Limited<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn read(content: &[u8], kind: Kind, memory: u64) -> Result<Vec<u8>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, content).unwrap();
        let mut data = decompressed(&Parts::open(&path).unwrap(), kind, memory, &(), false)?;
        let mut all = Vec::new();
        data.read_to_end(&mut all).map_err(problem)?;
        Ok(all)
    }

    #[test]
    fn a_dictionary_must_fit_into_memory() {
        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(6));
        xz.as_mut().unwrap().write_all(b"data").unwrap();
        let xz = xz.unwrap().finish().unwrap();
        // Magic number, a dictionary of 2 GB, a last block of 1 byte.
        let zst = [0x28, 0xb5, 0x2f, 0xfd, 0, 21 << 3, 9, 0, 0, b'x'];
        for (content, kind, enough) in [(&xz[..], Kind::Xz, 64 << 20), (&zst, Kind::Zst, 2 << 30)] {
            assert!(read(content, kind, enough).is_ok(), "{kind:?}");
            let result = read(content, kind, 1 << 20);
            assert!(matches!(result, Err(Error::NotEnoughMemory)), "{result:?}");
        }
    }

    #[test]
    fn dates_with_parts_of_a_second() {
        for (text, want) in [
            ("12", Some(12_000_000_000)),
            ("12.5", Some(12_500_000_000)),
            ("-1.25", Some(-1_250_000_000)),
            ("0.1234567891", Some(123_456_789)),
            ("99999999999999", None),
            ("1.x", None),
            ("", None),
        ] {
            assert_eq!(nanoseconds(text), want, "{text}");
        }
    }
}

//! `.7z`. Its files are in blocks, and most archives have a single large one, which can
//! only be read from its start.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read, Seek};

use sevenz_rust2::{Archive, Block, BlockDecoder, EncoderMethod, Error as SevenError};

use super::parts::Parts;
use super::{
    List, NO_DATE, NO_END, NOT_ON_WINDOWS, Opened, PIECE, Password, Reader, Room, Run, TOO_BIG,
    fill, guarded, in_parallel, memory_limit, problem, tidy,
};
use crate::drain::steps::{Step, Steps};
use crate::format::{Entry, EntryKind};
use crate::other::size_in;
use crate::{Error, Progress, Result, go_on, winfs};

pub(crate) fn open(
    mut parts: Parts,
    password: Option<&Password>,
    progress: &dyn Progress,
) -> Result<Opened> {
    check_end(&mut parts)?;
    let limit = usize::try_from(memory_limit() / 1024).unwrap_or(usize::MAX);
    let read = |password: &str| {
        Archive::read_with_memory_limit(&mut parts.clone(), &password.into(), limit)
    };
    // Only archives that hide the names ask for a password here.
    let (archive, header_password) = match read("") {
        Err(SevenError::PasswordRequired) => {
            let password = password.ok_or(Error::PasswordNeeded)?;
            let archive = read(password.as_str()).map_err(|e| match real_problem(e) {
                e @ (Error::Io { .. } | Error::NotEnoughMemory) => e,
                _ => Error::WrongPassword,
            })?;
            (archive, Some(password.clone()))
        }
        archive => (archive.map_err(real_problem)?, None),
    };
    let mut list = List::new();
    let mut entries = Vec::with_capacity(archive.files.len());
    for file in &archive.files {
        go_on(progress)?;
        entries.push(add(&mut list, file, &parts)?);
    }
    let is_locked = |block: &Block| block.coders.iter().any(|c| c.encoder_method_id() == AES);
    let locked = archive.blocks.iter().any(is_locked);
    let locked = locked || header_password.is_some();
    let reader = Box::new(SevenReader { archive, parts, entries, header_password });
    Ok(Opened { size: None, entries: list.entries, left_out: list.left_out, locked, reader })
}

const AES: &[u8] = EncoderMethod::ID_AES256_SHA256;

/// Its start says where it ends.
fn check_end(parts: &mut Parts) -> Result<()> {
    let mut start = [0; START as usize];
    let len = fill(parts, &mut start).map_err(problem)?;
    parts.rewind().map_err(problem)?;
    let mut crc = flate2::Crc::new();
    crc.update(&start[12..]);
    if len == start.len() && start[8..12] != crc.sum().to_le_bytes() {
        return Err(Error::damaged("its start makes no sense"));
    }
    let number = |at: usize| start[at..].first_chunk().map_or(0, |n| u64::from_le_bytes(*n));
    let end = START.checked_add(number(12)).and_then(|end| end.checked_add(number(20)));
    if len == start.len() && end.is_some_and(|end| end <= parts.len()) {
        return Ok(());
    }
    Err(parts.next_part().map_or_else(|| Error::damaged(NO_END), Error::MissingPart))
}

/// The length of the start.
const START: u64 = 32;

/// Returns the number of the entry, unless there is none for this file.
fn add(list: &mut List, file: &sevenz_rust2::ArchiveEntry, parts: &Parts) -> Result<Option<usize>> {
    const READONLY: u32 = 1;
    const HIDDEN: u32 = 2;
    const REPARSE_POINT: u32 = 0x400;
    const HAS_UNIX_MODE: u32 = 0x8000;
    // It only tells programs to delete an older file.
    if file.is_anti_item {
        return Ok(None);
    }
    let attributes = if file.has_windows_attributes { file.windows_attributes } else { 0 };
    let is_unix = attributes & HAS_UNIX_MODE != 0;
    let mode = if is_unix { attributes >> 16 & 0o170_000 } else { 0 };
    let mut path = tidy(&file.name.replace('\\', "/"));
    if path.is_empty() {
        if file.is_directory {
            return Ok(None);
        }
        // A single file may have no name. It is named after the archive, then.
        path = parts.stem();
    }
    let reason = match mode {
        0o120_000 => "links in .7z files can't be extracted yet",
        _ if attributes & REPARSE_POINT != 0 => "links in .7z files can't be extracted yet",
        0o010_000 | 0o020_000 | 0o060_000 | 0o140_000 => NOT_ON_WINDOWS,
        _ => "",
    };
    if !reason.is_empty() {
        list.leave_out(&path, reason)?;
        return Ok(None);
    }
    let size = if file.has_stream { file.size } else { 0 };
    let date = file.has_last_modified_date.then(|| u64::from(file.last_modified_date));
    let entry = Entry {
        path,
        kind: if file.is_directory {
            EntryKind::Dir
        } else {
            EntryKind::File { size, runs: Vec::new() }
        },
        modified_ns: date.and_then(winfs::file_time_to_ns).unwrap_or(NO_DATE),
        readonly: !is_unix && attributes & READONLY != 0,
        hidden: !is_unix && attributes & HIDDEN != 0,
    };
    list.add(entry).map(Some)
}

fn real_problem(e: SevenError) -> Error {
    match e {
        SevenError::Io(e, _) | SevenError::MaybeBadPassword(e) => problem(e),
        SevenError::MaxMemLimited { .. } => Error::NotEnoughMemory,
        SevenError::PasswordRequired => Error::PasswordNeeded,
        SevenError::UnsupportedCompressionMethod(method) => Error::NotSupported(method),
        SevenError::ChecksumVerificationFailed | SevenError::NextHeaderCrcMismatch => {
            Error::damaged("its checksum is wrong")
        }
        SevenError::Other(why) | SevenError::Unsupported(why) => Error::damaged(why),
        e => Error::damaged(e.to_string()),
    }
}

pub(crate) struct SevenReader {
    pub archive: Archive,
    pub parts: Parts,
    /// By file in the archive, the number of its entry.
    pub entries: Vec<Option<usize>>,
    /// One that opened the names, so it is right.
    pub header_password: Option<Password>,
}

impl Reader for SevenReader {
    fn check(&self, password: &Password) -> Result<()> {
        if self.header_password.as_ref().is_some_and(|known| known.as_str() == password.as_str()) {
            return Ok(());
        }
        self.check_with(password, &|_| true)
    }

    fn check_rest(&self, password: &Password, files: &[usize]) -> Result<()> {
        if self.header_password.is_some() {
            return self.check(password);
        }
        let files: HashSet<_> = files.iter().collect();
        let entries = self.entries.iter().enumerate();
        let left = entries.filter(|(_, entry)| entry.is_some_and(|entry| files.contains(&entry)));
        let block_of = |(file, _)| *self.archive.stream_map.file_block_index.get(file)?;
        let is_locked = |block: &usize| {
            let first = self.archive.stream_map.block_first_file_index.get(*block);
            first.is_some_and(|&file| self.archive.is_file_encrypted(file))
        };
        let blocks: HashSet<usize> = left.filter_map(block_of).filter(is_locked).collect();
        // Without any, there is nothing it could be wrong for.
        if blocks.is_empty() {
            return Ok(());
        }
        self.check_with(password, &|block| blocks.contains(&block))
    }

    /// Block by block, because a block can only be read from its start.
    fn steps(&self, entries: &[Entry]) -> Option<Steps> {
        let mut blocks: BTreeMap<usize, Step> = BTreeMap::new();
        for (file, entry) in self.entries.iter().enumerate() {
            let Some(entry) = *entry else { continue };
            let block = self.archive.stream_map.file_block_index.get(file).copied().flatten();
            let Some(block) = block.filter(|_| self.archive.files[file].has_stream) else {
                continue;
            };
            let step = blocks.entry(block).or_default();
            step.files.push(entry);
            step.writes = step.writes.saturating_add(size_in(entries, entry));
        }
        let len = self.parts.len();
        for (&block, step) in &mut blocks {
            for &stream in self.archive.blocks.get(block)?.packed_streams() {
                let (start, size) = self.packed_stream(block, stream)?;
                step.needs.push(start.min(len)..start.saturating_add(size).min(len));
            }
        }
        let mut start = [0; START as usize];
        self.parts.read_at(&mut start, 0).ok()?;
        let list_at = start[12..].first_chunk().map_or(0, |n| u64::from_le_bytes(*n));
        let keep = vec![0..START.min(len), START.saturating_add(list_at).min(len)..len];
        Some(Steps { list: blocks.into_values().collect(), keep })
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let mut wanted = wanted.to_vec();
        wanted.sort_unstable();
        let mut blocks: BTreeMap<usize, Vec<Wanted>> = BTreeMap::new();
        for (file, entry) in self.entries.iter().enumerate() {
            let Some(entry) = entry.filter(|entry| wanted.binary_search(entry).is_ok()) else {
                continue;
            };
            let block = self.archive.stream_map.file_block_index.get(file).copied().flatten();
            match block.filter(|_| self.archive.files[file].has_stream) {
                Some(block) => blocks.entry(block).or_default().push(Wanted { file, entry }),
                None => run.deliver(&[entry], &mut io::empty())?,
            }
        }
        let blocks: Vec<_> = blocks.into_iter().collect();
        let threads = run.threads.min(blocks.len()).max(1);
        let room = Room::new(run.memory_limit);
        in_parallel(
            threads,
            &blocks,
            || self.parts.clone(),
            |parts, (block, files)| {
                let how = |parts: &mut Parts| {
                    self.how(*block, parts, run.threads / threads, run.memory_limit)
                };
                let result = guarded(|| {
                    let how = how(parts).map_err(problem)?;
                    let _memory = room.take(how.memory);
                    self.read_block(*block, parts, &how, files, run)
                });
                let entries: Vec<_> = files.iter().map(|file| file.entry).collect();
                match result {
                    Err(Error::Damaged(why)) => {
                        run.fail(&entries, &format!("it is damaged: {why}"))
                    }
                    Err(Error::NotEnoughMemory) => run.fail(&entries, TOO_BIG),
                    Err(Error::NotSupported(method)) => {
                        let why = format!("it is compressed in a way zipit can't read ({method})");
                        run.fail(&entries, &why)
                    }
                    result => result,
                }
            },
        )
    }
}

struct Wanted {
    file: usize,
    entry: usize,
}

/// How to read a block.
#[derive(Debug, PartialEq)]
pub(crate) struct How {
    memory: u64,
    /// In KB. The library uses a single thread if there is one.
    limit: usize,
    threads: u32,
}

impl SevenReader {
    fn read_block(
        &self,
        block: usize,
        parts: &mut Parts,
        how: &How,
        wanted: &[Wanted],
        run: &Run,
    ) -> Result<()> {
        let mut wanted = wanted.iter().peekable();
        self.decode(block, parts, how, run.password, &mut |file, data| {
            match wanted.next_if(|wanted| wanted.file == file) {
                Some(wanted) => run.deliver(&[wanted.entry], data)?,
                None => skip(data, run.progress)?,
            }
            Ok(wanted.peek().is_some())
        })
    }

    /// Hands every file of a block to `each`, with its number, until that returns false.
    pub fn decode(
        &self,
        block: usize,
        parts: &mut Parts,
        how: &How,
        password: Option<&Password>,
        each: &mut dyn FnMut(usize, &mut dyn Read) -> Result<bool>,
    ) -> Result<()> {
        let password = password.map_or("", Password::as_str).into();
        let decoder = BlockDecoder::new_with_memory_limit(
            how.threads,
            how.limit,
            block,
            &self.archive,
            &password,
            parts,
        );
        let mut files = self.archive.stream_map.block_first_file_index[block]..;
        // The library's own error type has no room for ours.
        let mut stopped = None;
        let result = decoder.for_each_entries(&mut |_, data| {
            let Some(file) = files.next() else { return Ok(false) };
            each(file, data).map_err(|e| {
                stopped = Some(e);
                SevenError::Other("stopped".into())
            })
        });
        match stopped {
            Some(e) => Err(e),
            None => result.map(drop).map_err(real_problem),
        }
    }

    /// Tries the password on some of these blocks.
    fn check_with(&self, password: &Password, is_there: &dyn Fn(usize) -> bool) -> Result<()> {
        let blocks = &self.archive.stream_map.block_first_file_index;
        let blocks = blocks.iter().enumerate().filter(|&(block, _)| is_there(block));
        let blocks = blocks.filter_map(|(block, &file)| {
            let is_locked = self.archive.is_file_encrypted(file);
            is_locked.then_some((self.archive.files.get(file)?.size, block))
        });
        let mut blocks: Vec<_> = blocks.collect();
        blocks.sort_unstable();
        // Another one may tell if the first is damaged.
        for (_, block) in blocks.into_iter().take(3) {
            if self.opens(block, password)? {
                return Ok(());
            }
        }
        Err(Error::WrongPassword)
    }

    /// Whether the first file of a block can be read with this password.
    fn opens(&self, block: usize, password: &Password) -> Result<bool> {
        const ENOUGH: u64 = 16 << 20;
        let mut parts = self.parts.clone();
        let password = password.as_str().into();
        let limit = usize::try_from(memory_limit() / 1024).unwrap_or(usize::MAX);
        let decoder = BlockDecoder::new_with_memory_limit(
            1,
            limit,
            block,
            &self.archive,
            &password,
            &mut parts,
        );
        let result = guarded(|| {
            let read = decoder.for_each_entries(&mut |file, data| {
                io::copy(&mut data.take(ENOUGH), &mut io::sink())?;
                Ok(!file.has_stream)
            });
            read.map_err(real_problem)
        });
        match result {
            Ok(_) => Ok(true),
            Err(e @ Error::Io { .. }) => Err(e),
            // As far as anyone can tell, it is right.
            Err(Error::NotSupported(_) | Error::NotEnoughMemory) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    /// Several threads can read a block if it was packed in independent chunks. But then
    /// the library holds whole chunks in memory, so there must be room for them.
    pub fn how(
        &self,
        block: usize,
        parts: &mut Parts,
        threads: usize,
        limit: u64,
    ) -> io::Result<How> {
        let info = &self.archive.blocks[block];
        let mut needed = 0u64;
        let mut chunked = None;
        let mut only_simple = true;
        let mut stream = 0;
        for (i, coder) in info.coders.iter().enumerate() {
            let size = info.get_unpack_size_at_index(i);
            let settings = coder.properties();
            let number = settings.get(1..5).and_then(<[u8]>::first_chunk);
            let number = number.map_or(0, |n| u64::from(u32::from_le_bytes(*n)));
            needed += (8 << 20)
                + match coder.encoder_method_id() {
                    EncoderMethod::ID_LZMA => number.min(size),
                    EncoderMethod::ID_LZMA2 => {
                        let dictionary = dictionary(settings).min(size);
                        chunked = Some((stream, size, dictionary));
                        dictionary
                    }
                    EncoderMethod::ID_PPMD => {
                        only_simple = false;
                        number
                    }
                    EncoderMethod::ID_BCJ2
                    | EncoderMethod::ID_BCJ_X86
                    | EncoderMethod::ID_BCJ_ARM64
                    | EncoderMethod::ID_DELTA => 0,
                    _ => {
                        only_simple = false;
                        size.min(128 << 20)
                    }
                };
            stream += coder.num_in_streams();
        }
        let limit_kb = usize::try_from(limit / 1024).unwrap_or(usize::MAX);
        let alone = How { memory: needed, limit: limit_kb, threads: 1 };
        let Some((stream, size, dictionary)) = chunked.filter(|_| only_simple && threads > 1)
        else {
            return Ok(alone);
        };
        let Some((start, packed)) = self.packed_stream(block, stream) else { return Ok(alone) };
        let threads = threads as u64;
        let needed = [size, packed, dictionary.saturating_mul(threads)];
        let needed = needed.into_iter().fold(alone.memory, u64::saturating_add);
        if needed > limit || !has_chunks(parts, start, packed, size)? {
            return Ok(alone);
        }
        Ok(How { memory: needed, limit: usize::MAX, threads: threads.min(256) as u32 })
    }

    /// Where the data for this input of a block's methods is in the file, and its length. It
    /// has none if another method supplies it.
    fn packed_stream(&self, block: usize, stream: u64) -> Option<(u64, u64)> {
        let map = &self.archive.stream_map;
        let nth = self.archive.blocks[block].packed_streams().iter().position(|&s| s == stream)?;
        let number = map.block_first_pack_stream_index().get(block)? + nth;
        let offset = *map.pack_stream_offsets().get(number)?;
        let start = START.checked_add(self.archive.pack_pos())?.checked_add(offset)?;
        Some((start, *self.archive.pack_sizes().get(number)?))
    }
}

/// The dictionary that LZMA2's settings ask for.
fn dictionary(settings: &[u8]) -> u64 {
    match settings.first() {
        Some(&n @ 0..40) => u64::from(2 | n & 1) << (n / 2 + 11),
        _ => u64::from(u32::MAX),
    }
}

/// Whether LZMA2 data has several independent chunks, and unpacks to exactly `size`. Only
/// looks at the start of each piece.
fn has_chunks(parts: &Parts, start: u64, packed: u64, size: u64) -> io::Result<bool> {
    let (mut at, mut unpacked, mut chunks) = (0u64, 0u64, 0);
    // Pieces hold up to 64 KB. If there are more than this, they are tiny.
    for _ in 0..packed / (8 << 10) + 100 {
        let mut head = [0; 5];
        if at >= packed || parts.read_at(&mut head, start + at)? == 0 {
            return Ok(false);
        }
        let number = |at: usize| u64::from(u16::from_be_bytes([head[at], head[at + 1]])) + 1;
        chunks += u64::from(head[0] == 1 || head[0] >= 0xe0);
        match head[0] {
            0 => return Ok(chunks > 1 && unpacked == size),
            1 | 2 => {
                unpacked += number(1);
                at += 3 + number(1);
            }
            0x80.. => {
                unpacked += (u64::from(head[0] & 0x1f) << 16) + number(1);
                at += if head[0] >= 0xc0 { 6 } else { 5 } + number(3);
            }
            _ => return Ok(false),
        }
    }
    Ok(false)
}

pub(crate) fn skip(data: &mut dyn Read, progress: &dyn Progress) -> Result<()> {
    let mut buffer = vec![0; PIECE];
    loop {
        go_on(progress)?;
        if fill(data, &mut buffer).map_err(problem)? < buffer.len() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn several_threads_read_independent_chunks() {
        let how = |name: &str, limit: u64| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/7z").join(name);
            let mut parts = Parts::open(&path).unwrap();
            let archive = Archive::read(&mut parts, &"".into()).unwrap();
            let entries = vec![Some(0)];
            let reader =
                SevenReader { archive, parts: parts.clone(), entries, header_password: None };
            reader.how(0, &mut parts, 4, limit).unwrap()
        };
        let chunked = how("long-chunks.7z", 1 << 30);
        assert_eq!((chunked.limit, chunked.threads), (usize::MAX, 4));
        // The whole text has to fit.
        let text = 240_000 * 25;
        assert!((text..text + (20 << 20)).contains(&chunked.memory), "{chunked:?}");
        assert_eq!(how("long-chunks.7z", 10 << 20).threads, 1);
        assert_eq!(how("long-one-chunk.7z", 1 << 30).threads, 1);
        assert_eq!(how("program-bcj2.7z", 1 << 30).threads, 1);
    }

    #[test]
    fn dictionaries_of_lzma2() {
        let sizes = [(0, 4 << 10), (1, 6 << 10), (24, 16 << 20), (39, 3 << 30), (40, 0xffff_ffff)];
        for (settings, size) in sizes {
            assert_eq!(dictionary(&[settings]), size);
        }
    }
}

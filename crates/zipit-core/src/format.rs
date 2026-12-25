//! The `.zipit` file layout: header, blocks, index, footer.
//!
//! | Part | Bytes |
//! |---|---|
//! | Header, 16 | magic 8, version u16, flags u16 (bit 0: has a password), reserved u32 |
//! | Settings, 32 | only with a password: random 16, Argon2id memory in KB u32, passes u32, lanes u32, reserved u32 |
//! | Blocks | packed data, back to back |
//! | Index | postcard, compressed with zstd |
//! | Footer, 48 | index offset u64, packed length u64, raw length u64, checksum 16, magic 8 |
//!
//! Numbers are little-endian. Paths use `/` and are relative.
//!
//! With a password, every block and the index are encrypted with XChaCha20-Poly1305, and
//! each is 16 bytes longer. The header and the settings are authenticated with each of
//! them. The nonce is a byte (0 for blocks, 1 for the index), 15 zeros, and the block's
//! number as u64. The raw length of the index comes encrypted before it, as u64, and is 0
//! in the footer. The checksum in the footer is about the header, the settings and the
//! encrypted index.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::codec::short_hash;
use crate::crypt::{Key, Place, SEAL, Settings};
use crate::program::{archive_start, find_other};
use crate::{Error, Password, Result, winfs};

pub const MAGIC: [u8; 8] = *b"ZIPIT\x1a\r\n";
pub const VERSION: u16 = 1;
pub const MAX_BLOCK_RAW: u32 = 64 << 20;

pub(crate) const HEADER_LEN: u64 = 16;
/// The header and the settings for a password.
pub(crate) const LOCKED_START: usize = HEADER_LEN as usize + Settings::LEN;
pub(crate) const FOOTER_LEN: u64 = 48;
/// About how many bytes each item takes in memory, here and later while extracting.
/// A tiny hostile archive could otherwise fill the memory with its lists.
const BLOCK_MEMORY: u64 = 64;
const CHUNK_MEMORY: u64 = 24;
const RUN_MEMORY: u64 = 100;
pub(crate) const ENTRY_MEMORY: u64 = 500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockInfo {
    pub offset: u64,
    pub packed_len: u32,
    pub raw_len: u32,
    pub method: u8,
    /// What to undo after decompression: filter numbers and their settings. Version 1
    /// knows none, and leaves out files that need one.
    pub filters: Vec<u8>,
    pub hash: [u8; 16],
}

/// A piece of a block's original data.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub block: u32,
    pub offset: u32,
    pub len: u32,
}

/// Consecutive chunk numbers.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub first: u32,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EntryKind {
    File { size: u64, runs: Vec<Run> },
    Dir,
    Link { target: String, is_dir: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    /// Nanoseconds since 1970, negative before that.
    pub modified_ns: i64,
    pub readonly: bool,
    pub hidden: bool,
}

impl Entry {
    /// `None` for folders and links.
    pub fn file_size(&self) -> Option<u64> {
        match self.kind {
            EntryKind::File { size, .. } => Some(size),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Index {
    pub blocks: Vec<BlockInfo>,
    pub chunks: Vec<ChunkRef>,
    pub entries: Vec<Entry>,
}

/// Whether the file at `path` starts like an archive, or is a self-extracting one.
pub fn looks_like_archive(path: &Path) -> bool {
    let is_archive =
        |file: File| Ok(archive_start(&file)?.is_some() || find_other(&file)?.is_some());
    File::open(path).and_then(is_archive).unwrap_or(false)
}

pub fn write_header(w: &mut (impl Write + ?Sized)) -> io::Result<()> {
    w.write_all(&header(false))
}

fn header(is_locked: bool) -> [u8; HEADER_LEN as usize] {
    let mut header = [0; HEADER_LEN as usize];
    header[..8].copy_from_slice(&MAGIC);
    header[8..10].copy_from_slice(&VERSION.to_le_bytes());
    header[10] = is_locked.into();
    header
}

/// The key for a new archive, which starts with [`Key::start`].
pub(crate) fn new_key(password: &Password) -> Result<Key> {
    Key::new(password, &Settings::new()?, header(true))
}

/// Writes the index and footer. `index_offset` is the current position in the archive.
pub fn write_index(
    w: &mut (impl Write + ?Sized),
    index: &Index,
    index_offset: u64,
) -> io::Result<()> {
    write_index_with(w, index, index_offset, None)
}

pub(crate) fn write_index_with(
    w: &mut (impl Write + ?Sized),
    index: &Index,
    index_offset: u64,
    key: Option<&Key>,
) -> io::Result<()> {
    let count = u32::try_from(index.entries.len())
        .map_err(|_| io::Error::other("too many files for one archive"))?;
    let mut raw =
        postcard::to_stdvec(&(&index.blocks, &index.chunks, count)).map_err(io::Error::other)?;
    for entry in &index.entries {
        raw = postcard::to_extend(entry, raw).map_err(io::Error::other)?;
    }
    write_raw_index(w, &raw, index_offset, key)
}

fn write_raw_index(
    w: &mut (impl Write + ?Sized),
    raw: &[u8],
    index_offset: u64,
    key: Option<&Key>,
) -> io::Result<()> {
    let mut packed = zstd::bulk::compress(raw, 9)?;
    let mut raw_len = raw.len() as u64;
    if let Some(key) = key {
        packed.splice(..0, raw_len.to_le_bytes());
        key.seal(Place::Index, &mut packed).map_err(io::Error::other)?;
        raw_len = 0;
    }
    w.write_all(&packed)?;
    for number in [index_offset, packed.len() as u64, raw_len] {
        w.write_all(&number.to_le_bytes())?;
    }
    w.write_all(&index_hash(key.map_or(&[], |key| &key.start()[..]), &packed))?;
    w.write_all(&MAGIC)
}

fn index_hash(start: &[u8], packed: &[u8]) -> [u8; 16] {
    if start.is_empty() { short_hash(packed) } else { short_hash(&[start, packed].concat()) }
}

/// Reads the index and rejects anything that could not have been written by zipit.
///
/// Half of the memory is the limit for the index and what extracting it needs.
pub fn read_index(file: &mut (impl Read + Seek)) -> Result<Index> {
    read_index_with(file, None).map(|(index, _)| index)
}

/// Also returns the key if the archive has a password.
pub(crate) fn read_index_with(
    file: &mut (impl Read + Seek),
    password: Option<&Password>,
) -> Result<(Index, Option<Key>)> {
    read_index_within(file, password, winfs::total_ram() / 2)
}

fn read_index_within(
    file: &mut (impl Read + Seek),
    password: Option<&Password>,
    memory: u64,
) -> Result<(Index, Option<Key>)> {
    let len = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut header = Vec::new();
    file.by_ref().take(HEADER_LEN).read_to_end(&mut header)?;
    if !header.starts_with(&MAGIC) {
        return Err(Error::NotAnArchive);
    }
    if len < HEADER_LEN + FOOTER_LEN {
        return Err(cut_short());
    }
    let is_locked = header == self::header(true);
    if !is_locked && header != self::header(false) {
        return Err(Error::NewerVersion);
    }
    // Everything in front of the blocks that the checksum is about.
    let mut start = Vec::new();
    if is_locked {
        start = header;
        file.by_ref().take(Settings::LEN as u64).read_to_end(&mut start)?;
    }
    let blocks_at = HEADER_LEN.max(start.len() as u64);
    if len < blocks_at + FOOTER_LEN {
        return Err(cut_short());
    }

    let mut footer = [0; FOOTER_LEN as usize];
    file.seek(SeekFrom::Start(len - FOOTER_LEN))?;
    file.read_exact(&mut footer)?;
    if footer[40..] != MAGIC {
        return Err(cut_short());
    }
    let [offset, packed_len, mut raw_len] = [0, 8, 16].map(|at| {
        let mut number = [0; 8];
        number.copy_from_slice(&footer[at..at + 8]);
        u64::from_le_bytes(number)
    });
    if offset < blocks_at || offset.checked_add(packed_len) != Some(len - FOOTER_LEN) {
        return Err(Error::damaged("the file list is not where it should be"));
    }
    if packed_len > memory {
        return Err(Error::NotEnoughMemory);
    }

    file.seek(SeekFrom::Start(offset))?;
    let mut packed = Vec::new();
    file.by_ref().take(packed_len).read_to_end(&mut packed)?;
    if index_hash(&start, &packed) != footer[24..40] {
        return Err(Error::damaged("the file list does not match its checksum"));
    }
    let mut key = None;
    if let Some(settings) = start.last_chunk::<{ Settings::LEN }>() {
        if raw_len != 0 {
            return Err(unreadable());
        }
        // It isn't damaged, so if it can't be opened, that's the password.
        let settings = Settings::from_bytes(settings)?;
        let password = password.ok_or(Error::PasswordNeeded)?;
        let opened = Key::new(password, &settings, self::header(true))?;
        if !opened.open(Place::Index, &mut packed) {
            return Err(Error::WrongPassword);
        }
        let (len, rest) = packed.split_first_chunk().ok_or_else(unreadable)?;
        raw_len = u64::from_le_bytes(*len);
        packed = rest.to_vec();
        key = Some(opened);
    }
    // Grows as data arrives, so a false length can't reserve huge memory.
    let mut raw = Vec::new();
    zstd::stream::read::Decoder::new(&packed[..])
        .and_then(|d| d.take(raw_len.min(memory).saturating_add(1)).read_to_end(&mut raw))
        .map_err(|_| unreadable())?;
    let memory = memory.checked_sub(raw.len() as u64).ok_or(Error::NotEnoughMemory)?;
    if raw.len() as u64 != raw_len {
        return Err(unreadable());
    }
    let index = Decoder { rest: &raw, memory }.index()?;
    index.validate(blocks_at..offset, if is_locked { SEAL as u32 } else { 0 })?;
    Ok((index, key))
}

/// The end is missing, maybe because it is in another file.
pub(crate) const CUT_SHORT: &str = "the file is cut short or incomplete";

fn cut_short() -> Error {
    Error::damaged(CUT_SHORT)
}

fn unreadable() -> Error {
    Error::damaged("the file list can't be read")
}

/// Reads what [`write_index`] wrote, item by item, and stops before the items take more
/// than `memory` bytes.
struct Decoder<'a> {
    rest: &'a [u8],
    memory: u64,
}

impl<'a> Decoder<'a> {
    fn index(mut self) -> Result<Index> {
        let blocks = self.list(BLOCK_MEMORY)?;
        let chunks = self.list(CHUNK_MEMORY)?;
        let count: u32 = self.item()?;
        let mut entries = Vec::new();
        for _ in 0..count {
            entries.push(self.entry()?);
        }
        if !self.rest.is_empty() {
            return Err(unreadable());
        }
        Ok(Index { blocks, chunks, entries })
    }

    /// The same as reading an [`Entry`] in one go, but its runs are counted first.
    fn entry(&mut self) -> Result<Entry> {
        let path: String = self.item()?;
        // Extracting keeps about three copies of the name.
        self.spend(ENTRY_MEMORY + 3 * path.len() as u64)?;
        let kind = match self.item::<u32>()? {
            0 => EntryKind::File { size: self.item()?, runs: self.list(RUN_MEMORY)? },
            1 => EntryKind::Dir,
            2 => EntryKind::Link { target: self.item()?, is_dir: self.item()? },
            _ => return Err(unreadable()),
        };
        let (modified_ns, readonly, hidden) = self.item()?;
        Ok(Entry { path, kind, modified_ns, readonly, hidden })
    }

    fn list<T: Deserialize<'a>>(&mut self, memory_each: u64) -> Result<Vec<T>> {
        let count: u64 = self.item()?;
        // Every item takes at least a byte, so this is a false length.
        if count > self.rest.len() as u64 {
            return Err(unreadable());
        }
        self.spend(count.saturating_mul(memory_each))?;
        let mut items = Vec::with_capacity(count as usize);
        for _ in 0..count {
            items.push(self.item()?);
        }
        Ok(items)
    }

    fn item<T: Deserialize<'a>>(&mut self) -> Result<T> {
        let (item, rest) = postcard::take_from_bytes(self.rest).map_err(|_| unreadable())?;
        self.rest = rest;
        Ok(item)
    }

    fn spend(&mut self, bytes: u64) -> Result<()> {
        self.memory = self.memory.checked_sub(bytes).ok_or(Error::NotEnoughMemory)?;
        Ok(())
    }
}

impl Index {
    /// Blocks lie `within` the archive, and are at most this much longer than their data.
    fn validate(&self, within: Range<u64>, longer: u32) -> Result<()> {
        for b in &self.blocks {
            let end = b.offset.checked_add(b.packed_len.into());
            if b.offset < within.start
                || end.is_none_or(|end| end > within.end)
                || b.raw_len > MAX_BLOCK_RAW
                || b.packed_len > b.raw_len + longer
            {
                return Err(Error::damaged("a block has an impossible size or position"));
            }
        }

        // ends[n] is the total length of the first n chunks.
        let mut ends = Vec::with_capacity(self.chunks.len() + 1);
        let mut total = 0u64;
        let mut last_block = 0;
        ends.push(total);
        for c in &self.chunks {
            let block = self.blocks.get(c.block as usize);
            let end = c.offset.checked_add(c.len);
            if !block.zip(end).is_some_and(|(block, end)| end <= block.raw_len) {
                return Err(Error::damaged("a piece of a file is outside its block"));
            }
            // Extraction walks through pieces and blocks side by side.
            if c.len == 0 || c.block < last_block {
                return Err(Error::damaged("the pieces are not in order"));
            }
            last_block = c.block;
            total += u64::from(c.len);
            ends.push(total);
        }

        for entry in &self.entries {
            let EntryKind::File { size, runs } = &entry.kind else { continue };
            let sum = runs.iter().try_fold(0u64, |sum, run| {
                let first = ends.get(run.first as usize)?;
                let last = ends.get(run.first.checked_add(run.count)? as usize)?;
                sum.checked_add(last - first)
            });
            if sum != Some(*size) {
                return Err(Error::damaged(format!("the size of {} does not add up", entry.path)));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use std::io::Cursor;

    const INDEX_OFFSET: u64 = 316;

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry { path: path.into(), kind, modified_ns: 1_000_000_007, readonly: true, hidden: false }
    }

    fn sample() -> Index {
        let block = |offset, packed_len, raw_len, method| BlockInfo {
            offset,
            packed_len,
            raw_len,
            method,
            filters: vec![],
            hash: [method; 16],
        };
        Index {
            blocks: vec![block(16, 100, 1000, 1), block(116, 200, 200, 0)],
            chunks: vec![
                ChunkRef { block: 0, offset: 0, len: 600 },
                ChunkRef { block: 0, offset: 600, len: 400 },
                ChunkRef { block: 1, offset: 0, len: 200 },
            ],
            entries: vec![
                entry("日本語", EntryKind::Dir),
                entry(
                    "日本語/ünï.txt",
                    EntryKind::File { size: 1200, runs: vec![Run { first: 0, count: 3 }] },
                ),
                entry("link", EntryKind::Link { target: "日本語/ünï.txt".into(), is_dir: false }),
            ],
        }
    }

    fn first_file(index: &mut Index) -> (&mut u64, &mut Vec<Run>) {
        index
            .entries
            .iter_mut()
            .find_map(|e| match &mut e.kind {
                EntryKind::File { size, runs } => Some((size, runs)),
                _ => None,
            })
            .unwrap()
    }

    fn bytes(index: &Index) -> Vec<u8> {
        let mut out = Vec::new();
        write_header(&mut out).unwrap();
        out.resize(INDEX_OFFSET as usize, 0xAA);
        write_index(&mut out, index, INDEX_OFFSET).unwrap();
        out
    }

    fn read(bytes: &[u8]) -> crate::Result<Index> {
        read_index(&mut Cursor::new(bytes))
    }

    #[test]
    fn pieces_out_of_order_or_empty_are_damaged() {
        let mut swapped = sample();
        swapped.chunks.swap(1, 2);
        let mut empty = sample();
        empty.chunks.push(ChunkRef { block: 1, offset: 0, len: 0 });
        for index in [swapped, empty] {
            assert!(matches!(read(&bytes(&index)), Err(Error::Damaged(_))));
        }
    }

    #[test]
    fn index_survives_a_round_trip() {
        assert_eq!(read(&bytes(&sample())).unwrap(), sample());
    }

    #[test]
    fn other_files_are_not_archives() {
        for other in [&b""[..], b"hello", &[0; 100]] {
            assert!(matches!(read(other), Err(Error::NotAnArchive)));
        }
    }

    #[test]
    fn a_cut_archive_is_damaged() {
        let whole = bytes(&sample());
        for len in 8..whole.len() {
            assert!(matches!(read(&whole[..len]), Err(Error::Damaged(_))), "cut to {len}");
        }
    }

    #[test]
    fn a_changed_index_or_footer_byte_is_damaged() {
        let whole = bytes(&sample());
        for at in INDEX_OFFSET as usize..whole.len() {
            let mut b = whole.clone();
            b[at] ^= 0x10;
            assert!(matches!(read(&b), Err(Error::Damaged(_))), "byte {at}");
        }
    }

    #[test]
    fn newer_versions_and_flags_say_so() {
        for (at, value) in [(8, 2), (10, 2), (10, 3), (12, 1)] {
            let mut b = bytes(&sample());
            b[at] = value;
            assert!(matches!(read(&b), Err(Error::NewerVersion)), "byte {at}");
        }
    }

    /// Whoever wants only the other files can still get them.
    #[test]
    fn a_block_from_a_newer_version_does_not_spoil_the_list() {
        let mut index = sample();
        index.blocks[0].filters = vec![1];
        index.blocks[1].method = 9;
        assert_eq!(read(&bytes(&index)).unwrap(), index);
    }

    #[test]
    fn impossible_indexes_are_damaged() {
        type Change = fn(&mut Index);
        let bad: [(&str, Change); 9] = [
            ("block offset overflows", |i| i.blocks[0].offset = u64::MAX),
            ("block inside the header", |i| i.blocks[0].offset = 0),
            ("block runs into the index", |i| i.blocks[1].offset = INDEX_OFFSET - 199),
            ("block too large", |i| i.blocks[0].raw_len = MAX_BLOCK_RAW + 1),
            ("block grew when packed", |i| i.blocks[0].packed_len = i.blocks[0].raw_len + 1),
            ("chunk in a missing block", |i| i.chunks[0].block = 99),
            ("chunk outside its block", |i| i.chunks[0].offset = u32::MAX),
            ("run of missing chunks", |i| first_file(i).1[0].count = u32::MAX),
            ("wrong file size", |i| *first_file(i).0 += 1),
        ];
        for (what, change) in bad {
            let mut index = sample();
            change(&mut index);
            assert!(matches!(read(&bytes(&index)), Err(Error::Damaged(_))), "{what}");
        }
    }

    #[test]
    fn index_larger_than_declared_is_damaged() {
        let mut b = bytes(&sample());
        let raw_len_at = b.len() - 48 + 16;
        b[raw_len_at..raw_len_at + 8].copy_from_slice(&10u64.to_le_bytes());
        assert!(matches!(read(&b), Err(Error::Damaged(_))));
    }

    /// Tiny archives can hold huge lists, because lists of equal numbers shrink to nothing.
    #[test]
    fn a_list_that_needs_too_much_memory_is_refused() {
        const MB: usize = 1 << 20;
        let archive = |raw: &[u8]| {
            let mut b = Vec::new();
            write_header(&mut b).unwrap();
            write_raw_index(&mut b, raw, 16, None).unwrap();
            assert!(b.len() < 100_000);
            b
        };
        let number = |n: usize| postcard::to_stdvec(&n).unwrap();
        let file = |runs: usize| {
            let start = [&[1, b'a', 0, 0][..], &number(runs)].concat();
            [start, vec![0; 2 * runs], vec![0; 3]].concat()
        };
        let none = [0u8, 0];
        let lists = [
            ("blocks", [number(MB), vec![0; 21 * MB]].concat()),
            ("chunks", [&[0][..], &number(5 * MB), &vec![0; 15 * MB]].concat()),
            ("runs", [&none[..], &number(1), &file(4 * MB)].concat()),
            ("files", [&none[..], &number(MB), &file(0).repeat(MB)].concat()),
            ("text", vec![0; 65 * MB]),
        ];
        for (what, raw) in lists {
            let result = read_index_within(&mut Cursor::new(archive(&raw)), None, 64 << 20);
            assert!(
                matches!(result, Err(Error::NotEnoughMemory)),
                "{what}: {:?}",
                result.map(|_| ()).err()
            );
        }
        // A false length is damage, and must not reserve anything.
        for raw in [&number(usize::MAX)[..], &[&[0][..], &number(1 << 40)].concat()] {
            assert!(matches!(read(&archive(raw)), Err(Error::Damaged(_))));
        }
    }
}

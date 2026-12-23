//! The `.zipit` file layout: header, blocks, index, footer.
//!
//! | Part | Bytes |
//! |---|---|
//! | Header, 16 | magic 8, version u16, flags u16 (bit 0 is reserved for encryption), reserved u32 |
//! | Blocks | packed data, back to back |
//! | Index | postcard, compressed with zstd |
//! | Footer, 48 | index offset u64, packed length u64, raw length u64, checksum 16, magic 8 |
//!
//! Numbers are little-endian. Paths use `/` and are relative.

use std::io::{self, Read, Seek, SeekFrom, Write};

use serde::{Deserialize, Serialize};

use crate::codec::short_hash;
use crate::{Error, Result};

pub const MAGIC: [u8; 8] = *b"ZIPIT\x1a\r\n";
pub const VERSION: u16 = 1;
pub const MAX_BLOCK_RAW: u32 = 64 << 20;

const HEADER_LEN: u64 = 16;
const FOOTER_LEN: u64 = 48;
/// These two limits stop a tiny hostile archive from filling the memory.
const MAX_INDEX_RAW: u64 = 512 << 20;
const MAX_ENTRIES: u32 = 20_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockInfo {
    pub offset: u64,
    pub packed_len: u32,
    pub raw_len: u32,
    pub method: u8,
    /// Undone after decompression, last to first. Version 1 uses none.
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Index {
    pub blocks: Vec<BlockInfo>,
    pub chunks: Vec<ChunkRef>,
    pub entries: Vec<Entry>,
}

pub fn write_header(w: &mut impl Write) -> io::Result<()> {
    w.write_all(&MAGIC)?;
    w.write_all(&VERSION.to_le_bytes())?;
    w.write_all(&[0; 6])
}

/// Writes the index and footer. `index_offset` is the current position in the archive.
pub fn write_index(w: &mut impl Write, index: &Index, index_offset: u64) -> io::Result<()> {
    let count = u32::try_from(index.entries.len()).unwrap_or(u32::MAX);
    let mut raw =
        postcard::to_stdvec(&(&index.blocks, &index.chunks, count)).map_err(io::Error::other)?;
    for entry in &index.entries {
        raw = postcard::to_extend(entry, raw).map_err(io::Error::other)?;
    }
    if count > MAX_ENTRIES || raw.len() as u64 > MAX_INDEX_RAW {
        return Err(io::Error::other("too many files for one archive"));
    }
    write_raw_index(w, &raw, index_offset)
}

fn write_raw_index(w: &mut impl Write, raw: &[u8], index_offset: u64) -> io::Result<()> {
    let packed = zstd::bulk::compress(raw, 9)?;
    w.write_all(&packed)?;
    for number in [index_offset, packed.len() as u64, raw.len() as u64] {
        w.write_all(&number.to_le_bytes())?;
    }
    w.write_all(&short_hash(&packed))?;
    w.write_all(&MAGIC)
}

/// Reads the index and rejects anything that could not have been written by zipit.
pub fn read_index(file: &mut (impl Read + Seek)) -> Result<Index> {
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
    if header[8..10] != VERSION.to_le_bytes() || header[10..] != [0; 6] {
        return Err(Error::NewerVersion);
    }

    let mut footer = [0; FOOTER_LEN as usize];
    file.seek(SeekFrom::Start(len - FOOTER_LEN))?;
    file.read_exact(&mut footer)?;
    if footer[40..] != MAGIC {
        return Err(cut_short());
    }
    let [offset, packed_len, raw_len] = [0, 8, 16].map(|at| {
        let mut number = [0; 8];
        number.copy_from_slice(&footer[at..at + 8]);
        u64::from_le_bytes(number)
    });
    if offset < HEADER_LEN
        || offset.checked_add(packed_len) != Some(len - FOOTER_LEN)
        || raw_len > MAX_INDEX_RAW
    {
        return Err(Error::damaged("the file list is not where it should be"));
    }

    file.seek(SeekFrom::Start(offset))?;
    let mut packed = Vec::new();
    file.by_ref().take(packed_len).read_to_end(&mut packed)?;
    if short_hash(&packed) != footer[24..40] {
        return Err(Error::damaged("the file list does not match its checksum"));
    }
    // Grows as data arrives, so a false length can't reserve huge memory.
    let mut raw = Vec::new();
    zstd::stream::read::Decoder::new(&packed[..])
        .and_then(|d| d.take(raw_len + 1).read_to_end(&mut raw))
        .map_err(|_| unreadable())?;
    if raw.len() as u64 != raw_len {
        return Err(unreadable());
    }
    let index = decode(&raw)?;
    index.validate(offset)?;
    Ok(index)
}

fn cut_short() -> Error {
    Error::damaged("the file is cut short or incomplete")
}

fn unreadable() -> Error {
    Error::damaged("the file list can't be read")
}

fn decode(raw: &[u8]) -> Result<Index> {
    let ((blocks, chunks, count), mut rest): ((_, _, u32), _) =
        postcard::take_from_bytes(raw).map_err(|_| unreadable())?;
    if count > MAX_ENTRIES {
        return Err(Error::damaged("the file list claims too many files"));
    }
    let mut entries = Vec::new();
    for _ in 0..count {
        let (entry, after) = postcard::take_from_bytes(rest).map_err(|_| unreadable())?;
        entries.push(entry);
        rest = after;
    }
    if !rest.is_empty() {
        return Err(unreadable());
    }
    Ok(Index { blocks, chunks, entries })
}

impl Index {
    fn validate(&self, index_offset: u64) -> Result<()> {
        for b in &self.blocks {
            if !b.filters.is_empty() {
                return Err(Error::NewerVersion);
            }
            let end = b.offset.checked_add(b.packed_len.into());
            if b.offset < HEADER_LEN
                || end.is_none_or(|end| end > index_offset)
                || b.raw_len > MAX_BLOCK_RAW
                || b.packed_len > b.raw_len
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
    fn newer_versions_flags_and_filters_say_so() {
        for (at, value) in [(8, 2), (10, 1)] {
            let mut b = bytes(&sample());
            b[at] = value;
            assert!(matches!(read(&b), Err(Error::NewerVersion)), "byte {at}");
        }
        let mut index = sample();
        index.blocks[0].filters = vec![1];
        assert!(matches!(read(&bytes(&index)), Err(Error::NewerVersion)));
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

    #[test]
    fn too_many_entries_are_refused_before_reading_them() {
        let raw = postcard::to_stdvec(&([0u8; 0], [0u8; 0], 20_000_001u32)).unwrap();
        // Empty lists are one zero byte each, whatever they hold.
        let raw = [&[0, 0], &raw[..]].concat();
        let mut b = Vec::new();
        write_header(&mut b).unwrap();
        write_raw_index(&mut b, &raw, 16).unwrap();
        match read(&b) {
            Err(Error::Damaged(why)) => assert!(why.contains("too many"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}

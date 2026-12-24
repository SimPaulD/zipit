//! Cuts files into chunks, keeps one copy of each, and fills independent blocks.

use std::collections::HashMap;
use std::io::{self, Read};

use fastcdc::v2020::StreamCDC;

use crate::Result;
use crate::format::{ChunkRef, Run};

/// More distinct chunks than this are only cut from data that doesn't fit into
/// [`LARGEST_AVERAGE`] sized ones.
const MANY_CHUNKS: u64 = 4 << 20;
const SMALLEST_AVERAGE: usize = 8 << 10;
const LARGEST_AVERAGE: usize = 1 << 20;

/// Small chunks find more duplicates, but each one takes memory and space in the index,
/// so they grow with the amount of data.
fn average_chunk(total_bytes: u64) -> usize {
    let mut average = SMALLEST_AVERAGE;
    while average < LARGEST_AVERAGE && total_bytes > MANY_CHUNKS * average as u64 {
        average *= 2;
    }
    average
}

/// Roughly what a [`BlockBuilder`] needs to remember the chunks of this much data.
pub fn table_memory(total_bytes: u64) -> u64 {
    // A hash, a number and a position, in tables that double their size when full.
    const PER_CHUNK: u64 = 110;
    total_bytes / average_chunk(total_bytes) as u64 * PER_CHUNK
}

/// A full block of original data, ready to compress. Ids count up.
pub struct RawBlock {
    pub id: u32,
    pub data: Vec<u8>,
}

/// Receives each block as soon as it is full.
pub type Emit<'a> = &'a mut dyn FnMut(RawBlock) -> Result<()>;

pub struct BlockBuilder {
    block_size: usize,
    average_chunk: usize,
    current: Vec<u8>,
    next_block: u32,
    seen: HashMap<[u8; 32], u32>,
    chunks: Vec<ChunkRef>,
}

/// What an archive holds already.
#[derive(Default)]
pub struct Known {
    pub blocks: u32,
    pub chunks: Vec<ChunkRef>,
    /// The BLAKE3 hash of each chunk that may be used again, and its number.
    pub seen: HashMap<[u8; 32], u32>,
}

impl BlockBuilder {
    /// `total_bytes` is the size of all files together, as far as it is known. The first
    /// block gets the number after those that are `known`.
    pub fn new(block_size: usize, total_bytes: u64, known: Known) -> Self {
        let average_chunk = average_chunk(total_bytes);
        assert!(block_size >= 4 * average_chunk, "a chunk must fit into a block");
        Self {
            block_size,
            average_chunk,
            current: Vec::new(),
            next_block: known.blocks,
            seen: known.seen,
            chunks: known.chunks,
        }
    }

    /// Adds a file and returns its size and the chunks that make it up.
    ///
    /// The outer error comes from `emit` and ends the packing. The inner one means that
    /// this file could not be read; the builder is still good for other files.
    pub fn add_file(
        &mut self,
        mut r: impl Read,
        emit: Emit,
    ) -> Result<io::Result<(u64, Vec<Run>)>> {
        let (min, max) = (self.average_chunk / 4, self.average_chunk * 4);
        // Small files are one chunk, and skipping the chunker saves its buffer.
        let mut head = Vec::new();
        if let Err(e) = r.by_ref().take(min as u64 + 1).read_to_end(&mut head) {
            return Ok(Err(e));
        }
        let mut size = 0;
        let mut runs = Vec::new();
        if head.len() <= min {
            if !head.is_empty() {
                size = head.len() as u64;
                push_id(&mut runs, self.add_chunk(&head, emit)?);
            }
            return Ok(Ok((size, runs)));
        }
        for chunk in StreamCDC::new((&head[..]).chain(r), min, self.average_chunk, max) {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => return Ok(Err(e.into())),
            };
            size += chunk.data.len() as u64;
            push_id(&mut runs, self.add_chunk(&chunk.data, emit)?);
        }
        Ok(Ok((size, runs)))
    }

    /// Makes the next file start in a new block.
    pub fn end_group(&mut self, emit: Emit) -> Result<()> {
        if self.current.is_empty() {
            return Ok(());
        }
        let block = RawBlock { id: self.next_block, data: std::mem::take(&mut self.current) };
        self.next_block += 1;
        emit(block)
    }

    pub fn finish(mut self, emit: Emit) -> Result<Vec<ChunkRef>> {
        self.end_group(emit)?;
        Ok(self.chunks)
    }

    fn add_chunk(&mut self, data: &[u8], emit: Emit) -> Result<u32> {
        let hash = *blake3::hash(data).as_bytes();
        if let Some(&id) = self.seen.get(&hash) {
            return Ok(id);
        }
        if self.current.len() + data.len() > self.block_size {
            self.end_group(emit)?;
        }
        let id = self.chunks.len() as u32;
        self.chunks.push(ChunkRef {
            block: self.next_block,
            offset: self.current.len() as u32,
            len: data.len() as u32,
        });
        self.current.extend_from_slice(data);
        self.seen.insert(hash, id);
        Ok(id)
    }
}

fn push_id(runs: &mut Vec<Run>, id: u32) {
    match runs.last_mut() {
        Some(run) if run.first + run.count == id => run.count += 1,
        _ => runs.push(Run { first: id, count: 1 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    fn noise(seed: &str, n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        blake3::Hasher::new().update(seed.as_bytes()).finalize_xof().fill(&mut v);
        v
    }

    struct Built {
        blocks: Vec<Vec<u8>>,
        files: Vec<(u64, Vec<Run>)>,
        chunks: Vec<ChunkRef>,
    }

    fn build(block_size: usize, inputs: &[&[u8]]) -> Built {
        let mut blocks = Vec::new();
        let mut emit = |b: RawBlock| {
            assert_eq!(b.id as usize, blocks.len(), "blocks come out in order");
            blocks.push(b.data);
            Ok(())
        };
        let mut builder = BlockBuilder::new(block_size, 0, Known::default());
        let files =
            inputs.iter().map(|i| builder.add_file(*i, &mut emit).unwrap().unwrap()).collect();
        let chunks = builder.finish(&mut emit).unwrap();
        Built { blocks, files, chunks }
    }

    impl Built {
        fn stored(&self) -> usize {
            self.blocks.iter().map(Vec::len).sum()
        }

        fn rebuild(&self, file: usize) -> Vec<u8> {
            let mut out = Vec::new();
            for run in &self.files[file].1 {
                for id in run.first..run.first + run.count {
                    let c = self.chunks[id as usize];
                    let block = &self.blocks[c.block as usize];
                    out.extend_from_slice(&block[c.offset as usize..(c.offset + c.len) as usize]);
                }
            }
            out
        }
    }

    #[test]
    fn copies_are_stored_once() {
        let data = noise("a", 5_000_000);
        let built = build(4 * MIB, &[&data, &data]);
        assert_eq!(built.stored(), 5_000_000);
        assert!(built.rebuild(1) == data);
    }

    #[test]
    fn an_insertion_near_the_start_keeps_most_duplicates() {
        let data = noise("a", 5_000_000);
        let mut edited = data.clone();
        edited.splice(1000..1000, [42; 100]);
        let built = build(4 * MIB, &[&data, &edited]);
        assert!(built.stored() < 5_500_000, "stored {}", built.stored());
        assert!(built.rebuild(1) == edited);
    }

    #[test]
    fn small_changes_cost_little() {
        let data = noise("a", 5_000_000);
        let mut edited = data.clone();
        for at in (0..5_000_000).step_by(250_000) {
            edited[at] ^= 1;
        }
        let built = build(4 * MIB, &[&data, &edited]);
        assert!(built.stored() < 5_500_000, "stored {}", built.stored());
        assert!(built.rebuild(1) == edited);
    }

    #[test]
    fn pieces_grow_with_the_amount_of_data() {
        const GIB: u64 = 1 << 30;
        let cases = [
            (0, 8),
            (32 * GIB, 8),
            (32 * GIB + 1, 16),
            (100 * GIB, 32),
            (1024 * GIB, 256),
            (u64::MAX, 1024),
        ];
        for (total, kib) in cases {
            assert_eq!(average_chunk(total), kib << 10, "{total}");
        }
        // The largest pieces must still fit into the smallest blocks.
        assert!(4 * average_chunk(u64::MAX) <= crate::Mode::Fast.block_size());
    }

    #[test]
    fn blocks_never_exceed_the_limit_and_chunks_never_cross_them() {
        let built = build(MIB, &[&noise("a", 3_000_000), &noise("b", 700_000), b"tiny"]);
        assert!(built.blocks.len() >= 4);
        assert!(built.blocks.iter().all(|b| !b.is_empty() && b.len() <= MIB));
        for c in &built.chunks {
            assert!((c.offset + c.len) as usize <= built.blocks[c.block as usize].len());
        }
    }

    #[test]
    fn runs_and_chunks_rebuild_each_file() {
        let inputs = [vec![], vec![9], noise("big", 5_000_000)];
        let built = build(MIB, &[&inputs[0], &inputs[1], &inputs[2]]);
        for (i, input) in inputs.iter().enumerate() {
            assert_eq!(built.files[i].0, input.len() as u64);
            assert!(built.rebuild(i) == *input, "file {i}");
        }
        assert_eq!(built.files[2].1.len(), 1, "neighbouring chunks share one run");
    }

    #[test]
    fn a_read_error_is_kept_apart_and_later_files_still_work() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("bad sector"))
            }
        }
        let data = noise("a", 100_000);
        let mut blocks = Vec::new();
        let mut emit = |b: RawBlock| {
            blocks.push(b.data);
            Ok(())
        };
        let mut builder = BlockBuilder::new(MIB, 0, Known::default());
        let broken = builder.add_file((&data[..]).chain(Broken), &mut emit).unwrap();
        assert_eq!(broken.unwrap_err().to_string(), "bad sector");
        let (size, runs) = builder.add_file(&data[..], &mut emit).unwrap().unwrap();
        let chunks = builder.finish(&mut emit).unwrap();
        let built = Built { blocks, files: vec![(size, runs)], chunks };
        assert!(built.rebuild(0) == data);
    }

    #[test]
    fn end_group_starts_a_new_block() {
        let mut blocks = Vec::new();
        let mut emit = |b: RawBlock| {
            blocks.push(b.data);
            Ok(())
        };
        let mut builder = BlockBuilder::new(MIB, 0, Known::default());
        builder.add_file(&b"first"[..], &mut emit).unwrap().unwrap();
        builder.end_group(&mut emit).unwrap();
        builder.end_group(&mut emit).unwrap();
        builder.add_file(&b"second"[..], &mut emit).unwrap().unwrap();
        builder.finish(&mut emit).unwrap();
        assert_eq!(blocks, [b"first".to_vec(), b"second".to_vec()]);
    }
}

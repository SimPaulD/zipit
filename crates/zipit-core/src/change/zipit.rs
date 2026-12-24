//! `.zipit`: a block is copied as it is, unless some of its data belongs to no file anymore.

use std::ops::Range;

use super::{Kept, Plan, Shifted};
use crate::builder::Known;
use crate::codec::workers_for;
use crate::crypt::Place;
use crate::extract::{Source, unpack_block};
use crate::format::{BlockInfo, ChunkRef, Entry, EntryKind, Index, Run};
use crate::write::zipit::{Unfinished, compress, info};
use crate::write::{Target, Written, pipeline};
use crate::{Archive, Error, PackOptions, Progress, Result};

pub(super) fn rewrite(
    old: &Archive,
    plan: Plan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let (source, index) = old.own().ok_or(Error::NotAnArchive)?;
    let size = |kept: &Kept| old.entries().get(kept.entry).and_then(Entry::file_size);
    let before = plan.keep.iter().filter_map(size).fold(0, u64::saturating_add);
    let total = before.saturating_add(plan.add.total_bytes);
    let used = used_chunks(index, &plan.keep);
    let stay = Stay::new(index, &used)?;
    let packed = stay.blocks.iter().map(|block| u64::from(block.packed_len));
    if packed.sum::<u64>() > source.0.len() {
        return Err(Error::damaged("its blocks share their data"));
    }

    // A new key each time: the same one must never encrypt two different things.
    let mut archive = Unfinished::new(out, opts.password.as_ref())?;
    for kept in &plan.keep {
        let entry = index.entries.get(kept.entry).ok_or(Error::NotAnArchive)?;
        let mut entry = Entry { path: kept.path.clone(), ..entry.clone() };
        if let EntryKind::File { runs, .. } = &mut entry.kind {
            stay.renumber(runs);
        }
        archive.entries.push(entry);
    }
    let mut known = Known { blocks: stay.blocks.len() as u32, ..Default::default() };
    // Only then does it matter what is there already.
    let compare = plan.add.total_bytes > 0;
    let job = Job { old, source, opts, compare, share: (before, total) };
    job.copy_blocks(&stay, &mut archive, &mut known, progress)?;
    known.chunks = stay.chunks;
    let progress = &Shifted { before, total, progress };
    archive.add_files(plan.add, known, before, opts, progress)?;
    archive.finish()
}

/// Whether each chunk belongs to a file that stays.
fn used_chunks(index: &Index, keep: &[Kept]) -> Vec<bool> {
    // How many more runs there are from here on. In a hostile list, millions of long ones
    // may overlap.
    let mut change = vec![0i64; index.chunks.len() + 1];
    let entries = keep.iter().filter_map(|kept| index.entries.get(kept.entry));
    for entry in entries {
        let EntryKind::File { runs, .. } = &entry.kind else { continue };
        for run in runs {
            let (first, end) = (run.first as usize, run.first as usize + run.count as usize);
            if end < change.len() {
                change[first] += 1;
                change[end] -= 1;
            }
        }
    }
    change.pop();
    let runs = change.into_iter().scan(0, |runs, change| {
        *runs += change;
        Some(*runs > 0)
    });
    runs.collect()
}

/// A block of which at least a part stays.
struct Block {
    /// In the old archive.
    number: u32,
    packed_len: u32,
    /// The new numbers of its chunks.
    chunks: Range<usize>,
    /// Where they are in the old block, unless all of it stays.
    pieces: Option<Vec<(u32, u32)>>,
}

struct Stay {
    blocks: Vec<Block>,
    chunks: Vec<ChunkRef>,
    /// The new number of each old chunk that stays.
    numbers: Vec<u32>,
}

impl Stay {
    fn new(index: &Index, used: &[bool]) -> Result<Self> {
        let mut stay = Self { blocks: Vec::new(), chunks: Vec::new(), numbers: Vec::new() };
        let all: Vec<_> = index.chunks.iter().zip(used).collect();
        // They are in the order of the blocks.
        for group in all.chunk_by(|(a, _), (b, _)| a.block == b.block) {
            let Some(number) = group.first().map(|(chunk, _)| chunk.block) else { continue };
            let info = index.blocks.get(number as usize).ok_or(Error::NotAnArchive)?;
            let start = stay.chunks.len();
            let staying = group.iter().filter(|(_, used)| **used).map(|(chunk, _)| **chunk);
            let staying: Vec<ChunkRef> = staying.collect();
            let len: u64 = staying.iter().map(|chunk| u64::from(chunk.len)).sum();
            if len > info.raw_len.into() {
                return Err(Error::damaged("the pieces of a block overlap"));
            }
            let is_whole = staying.len() == group.len() && len == info.raw_len.into();
            let block = stay.blocks.len() as u32;
            let (mut next, mut at) = (start as u32, 0);
            for (_, used) in group {
                stay.numbers.push(next);
                next += u32::from(**used);
            }
            for chunk in &staying {
                let offset = if is_whole { chunk.offset } else { at };
                at += chunk.len;
                stay.chunks.push(ChunkRef { block, offset, len: chunk.len });
            }
            if !staying.is_empty() {
                let pieces = staying.iter().map(|chunk| (chunk.offset, chunk.len));
                stay.blocks.push(Block {
                    number,
                    packed_len: info.packed_len,
                    chunks: start..stay.chunks.len(),
                    pieces: (!is_whole).then(|| pieces.collect()),
                });
            }
        }
        Ok(stay)
    }

    /// Everything in these runs stays, so what follows each other still does.
    fn renumber(&self, runs: &mut Vec<Run>) {
        let old = std::mem::take(runs);
        for run in old.into_iter().filter(|run| run.count > 0) {
            let first = self.numbers.get(run.first as usize).copied().unwrap_or(0);
            match runs.last_mut() {
                Some(last) if last.first + last.count == first => last.count += run.count,
                _ => runs.push(Run { first, count: run.count }),
            }
        }
    }
}

struct Job<'a> {
    old: &'a Archive,
    source: Source<'a>,
    opts: &'a PackOptions,
    /// Whether the hash of every chunk is needed.
    compare: bool,
    /// The size of the files that stay, and of all.
    share: (u64, u64),
}

/// A block for the new archive, and the hashes of its chunks.
struct Copied<'a> {
    info: BlockInfo,
    packed: Vec<u8>,
    hashes: Vec<[u8; 32]>,
    block: &'a Block,
}

impl Job<'_> {
    fn copy_blocks(
        &self,
        stay: &Stay,
        archive: &mut Unfinished<dyn Target + '_>,
        known: &mut Known,
        progress: &dyn Progress,
    ) -> Result<()> {
        let (size, total) = self.share;
        let index = |block: &Block| self.old.own()?.1.blocks.get(block.number as usize);
        let raw_len = |block: &Block| index(block).map_or(0, |info| u64::from(info.raw_len));
        let all: u64 = stay.blocks.iter().map(raw_len).sum();
        let largest = stay.blocks.iter().map(raw_len).max().unwrap_or(0).max(1);
        let PackOptions { mode, threads, memory_limit, .. } = *self.opts;
        // The packed block, its data, and what is left of that.
        let fits = usize::try_from(memory_limit / (3 * largest)).unwrap_or(usize::MAX);
        let workers = workers_for(mode, threads, memory_limit).min(fits).max(1);
        let (key, blocks) = (archive.key.as_ref(), &mut archive.blocks);
        pipeline::run(
            (total, workers),
            progress,
            |emit, stop| {
                let mut read = 0;
                for (number, block) in stay.blocks.iter().enumerate() {
                    if stop() {
                        return Err(Error::Cancelled);
                    }
                    read += raw_len(block);
                    // Blocks can hold more or less than the files that use them.
                    let done = u128::from(size) * u128::from(read) / u128::from(all.max(1));
                    emit((number as u64, block), done as u64)?;
                }
                Ok(())
            },
            |(number, block), part| {
                let mut copied = self.copy(block, stay, part)?;
                if let Some(key) = key {
                    key.seal(Place::Block(number), &mut copied.packed)?;
                }
                Ok(copied)
            },
            |Copied { info, packed, hashes, block }, read| {
                blocks.put(info, &packed)?;
                for (hash, chunk) in hashes.into_iter().zip(block.chunks.clone()) {
                    known.seen.entry(hash).or_insert(chunk as u32);
                }
                progress.update(read, total, blocks.at);
                Ok(())
            },
        )
    }

    fn copy<'b>(&self, block: &'b Block, stay: &Stay, part: &pipeline::Part) -> Result<Copied<'b>> {
        let (info_before, packed) = self.old.packed_block(self.source, block.number)?;
        let mut copied = Copied { info: info_before.clone(), packed, hashes: Vec::new(), block };
        if block.pieces.is_none() && !self.compare {
            return Ok(copied);
        }
        let mut data = unpack_block(info_before, &copied.packed)?;
        if let Some(pieces) = &block.pieces {
            let pieces = pieces.iter().filter_map(|&(offset, len)| {
                data.get(offset as usize..offset as usize + len as usize)
            });
            data = pieces.collect::<Vec<_>>().concat();
            let packed = compress(&data, self.opts.mode, part)?;
            copied.info = info(&packed);
            copied.packed = packed.data;
        }
        if self.compare {
            let chunks = stay.chunks.get(block.chunks.clone()).unwrap_or_default();
            let hash = |chunk: &ChunkRef| {
                let piece = data.get(chunk.offset as usize..)?.get(..chunk.len as usize)?;
                Some(*blake3::hash(piece).as_bytes())
            };
            copied.hashes = chunks.iter().filter_map(hash).collect();
        }
        Ok(copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_file_uses_stays() {
        let chunk = |block, offset, len| ChunkRef { block, offset, len };
        let block = |raw_len| BlockInfo {
            offset: 16,
            packed_len: raw_len,
            raw_len,
            method: 0,
            filters: Vec::new(),
            hash: [0; 16],
        };
        let runs = |runs: &[(u32, u32)]| {
            let runs = runs.iter().map(|&(first, count)| Run { first, count }).collect();
            let kind = EntryKind::File { size: 0, runs };
            Entry { path: "a".into(), kind, modified_ns: 0, readonly: false, hidden: false }
        };
        let index = Index {
            blocks: vec![block(20), block(20), block(20), block(20)],
            // Nothing says what the last 5 bytes of the last block are.
            chunks: vec![
                chunk(0, 0, 10),
                chunk(0, 10, 10),
                chunk(1, 0, 20),
                chunk(2, 0, 5),
                chunk(2, 5, 5),
                chunk(2, 10, 10),
                chunk(3, 0, 15),
            ],
            entries: vec![
                runs(&[(0, 2), (3, 1), (5, 1)]),
                runs(&[(2, 1)]),
                runs(&[(5, 2), (0, 0)]),
            ],
        };
        let keep = [0, 2].map(|entry| Kept { entry, path: String::new() });
        let used = used_chunks(&index, &keep);
        assert_eq!(used, [true, true, false, true, false, true, true]);
        let stay = Stay::new(&index, &used).unwrap();
        let blocks: Vec<_> = stay.blocks.iter().map(|b| (b.number, b.pieces.clone())).collect();
        let want = [(0, None), (2, Some(vec![(0, 5), (10, 10)])), (3, Some(vec![(0, 15)]))];
        assert_eq!(blocks, want);
        let chunks =
            [chunk(0, 0, 10), chunk(0, 10, 10), chunk(1, 0, 5), chunk(1, 5, 10), chunk(2, 0, 15)];
        assert_eq!(stay.chunks, chunks);
        let mut runs = vec![Run { first: 0, count: 2 }, Run { first: 3, count: 1 }];
        stay.renumber(&mut runs);
        assert_eq!(runs, [Run { first: 0, count: 3 }]);

        // A small archive must not become a huge one.
        let chunks = vec![chunk(0, 0, 15), chunk(0, 5, 15), chunk(1, 0, 20)];
        let index = Index { chunks, ..index };
        assert!(matches!(Stay::new(&index, &[true, true, false]), Err(Error::Damaged(_))));
    }
}

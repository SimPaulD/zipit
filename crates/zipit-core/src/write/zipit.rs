//! `.zipit`. The format is in [`crate::format`].

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::pipeline::{self, Emit, Part, Stop};
use super::{Target, Written};
use crate::builder::{BlockBuilder, RawBlock, table_memory};
use crate::codec::{PackedBlock, compress_block, store_block, workers_for};
use crate::format::{
    BlockInfo, ChunkRef, Entry, EntryKind, HEADER_LEN, Index, write_header, write_index,
};
use crate::scan::{ItemKind, Scan};
use crate::{Error, Mode, PackOptions, Progress, Result, Skipped};

pub(super) fn write(
    scan: Scan,
    mut out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    write_header(&mut out)?;
    let (index, skipped, unreadable) = write_blocks(scan, out, opts, progress)?;
    let end = index.blocks.last().map_or(HEADER_LEN, |b| b.offset + u64::from(b.packed_len));
    write_index(&mut out, &index, end)?;
    let sizes = index.entries.iter().filter_map(Entry::file_size);
    let (files, raw_bytes) = sizes.fold((0, 0), |(n, sum), size| (n + 1, sum + size));
    let entries = index.entries.len() as u64;
    Ok(Written { entries, files, raw_bytes, skipped, unreadable, hash: None })
}

type Packed = (Index, Vec<Skipped>, bool);

fn write_blocks(
    scan: Scan,
    out: &mut (impl Write + Send + ?Sized),
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Packed> {
    let total = scan.total_bytes;
    let for_blocks = opts.memory_limit.saturating_sub(table_memory(total));
    let workers = workers_for(opts.mode, opts.threads, for_blocks);
    let mut blocks: Vec<BlockInfo> = Vec::new();
    let mut offset = HEADER_LEN;
    let (mut index, skipped, unreadable) = pipeline::run(
        (total, workers),
        progress,
        |emit, stop| read_files(scan, opts.mode, emit, stop),
        |block, part| compress(&block, opts.mode, part),
        |packed, read| {
            out.write_all(&packed.data)?;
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
            progress.update(read.min(total), total, offset);
            Ok(())
        },
    )?;
    index.blocks = blocks;
    Ok((index, skipped, unreadable))
}

fn compress(block: &RawBlock, mode: Mode, part: &Part) -> Result<PackedBlock> {
    let finished = Cell::new(0);
    let compress = || {
        compress_block(&block.data, mode, &|bytes| {
            finished.set(finished.get() + bytes);
            part.done(finished.get(), block.data.len() as u64)
        })
    };
    // A block that crashes the compressor can still be stored as it is.
    catch_unwind(AssertUnwindSafe(compress)).unwrap_or_else(|_| Ok(store_block(&block.data)))
}

fn read_files(scan: Scan, mode: Mode, emit: Emit<RawBlock>, stop: Stop) -> Result<Packed> {
    let read = Cell::new(0);
    let mut emit = |block| emit(block, read.get());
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
    let chunks: Vec<ChunkRef> = builder.finish(&mut emit)?;
    Ok((Index { blocks: Vec::new(), chunks, entries }, skipped, unreadable))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan;
    use std::fs;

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
            let result = write_blocks(scan, &mut Full { left }, &opts, &());
            let Err(Error::Io { source, .. }) = result else { panic!("not an error: {left}") };
            assert_eq!(source.kind(), io::ErrorKind::StorageFull);
        }
    }
}

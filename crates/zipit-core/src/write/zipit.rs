//! `.zipit`. The format is in [`crate::format`].

use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::pipeline::{self, Emit, Part, Stop};
use super::{Target, Written};
use crate::builder::{BlockBuilder, Known, RawBlock, table_memory};
use crate::codec::{PackedBlock, compress_block, store_block, workers_for};
use crate::crypt::{Key, Place};
use crate::format::{
    BlockInfo, ChunkRef, Entry, EntryKind, HEADER_LEN, Index, new_key, write_header,
    write_index_with,
};
use crate::scan::{ItemKind, Scan};
use crate::{Error, Mode, PackOptions, Password, Progress, Result, Skipped};

pub(super) fn write(
    scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let mut archive = Unfinished::new(out, opts.password.as_ref())?;
    archive.add_files(scan, Known::default(), 0, opts, progress)?;
    archive.finish()
}

/// A new archive without its list.
pub(crate) struct Unfinished<'a, W: Write + Send + ?Sized> {
    pub blocks: Blocks<'a, W>,
    pub key: Option<Key>,
    pub entries: Vec<Entry>,
    pub chunks: Vec<ChunkRef>,
    skipped: Vec<Skipped>,
    unreadable: bool,
}

pub(crate) struct Blocks<'a, W: Write + Send + ?Sized> {
    out: &'a mut W,
    pub at: u64,
    pub list: Vec<BlockInfo>,
}

impl<W: Write + Send + ?Sized> Blocks<'_, W> {
    /// The place and the packed length of `block` are found out here.
    pub fn put(&mut self, block: BlockInfo, packed: &[u8]) -> Result<()> {
        self.out.write_all(packed)?;
        let packed_len = packed.len() as u32;
        self.list.push(BlockInfo { offset: self.at, packed_len, ..block });
        self.at += u64::from(packed_len);
        Ok(())
    }
}

impl<'a, W: Write + Send + ?Sized> Unfinished<'a, W> {
    pub fn new(out: &'a mut W, password: Option<&Password>) -> Result<Self> {
        let key = password.map(new_key).transpose()?;
        let at = match &key {
            Some(key) => {
                out.write_all(key.start())?;
                key.start().len() as u64
            }
            None => {
                write_header(out)?;
                HEADER_LEN
            }
        };
        Ok(Self {
            blocks: Blocks { out, at, list: Vec::new() },
            key,
            entries: Vec::new(),
            chunks: Vec::new(),
            skipped: Vec::new(),
            unreadable: false,
        })
    }

    /// `known` is what the archive holds already, and `size` that of the files in it.
    pub fn add_files(
        &mut self,
        scan: Scan,
        known: Known,
        size: u64,
        opts: &PackOptions,
        progress: &dyn Progress,
    ) -> Result<()> {
        let total = scan.total_bytes;
        let all = size.saturating_add(total);
        let for_blocks = opts.memory_limit.saturating_sub(table_memory(all));
        let workers = workers_for(opts.mode, opts.threads, for_blocks);
        let builder = BlockBuilder::new(opts.mode.block_size(), all, known);
        let (key, blocks) = (self.key.as_ref(), &mut self.blocks);
        let read = pipeline::run(
            (total, workers),
            progress,
            |emit, stop| read_files(scan, builder, emit, stop),
            |block, part| {
                let mut packed = compress(&block.data, opts.mode, part)?;
                if let Some(key) = key {
                    key.seal(Place::Block(block.id.into()), &mut packed.data)?;
                }
                Ok(packed)
            },
            |packed, read| {
                blocks.put(info(&packed), &packed.data)?;
                progress.update(read.min(total), total, blocks.at);
                Ok(())
            },
        )?;
        self.entries.extend(read.entries);
        self.chunks = read.chunks;
        self.skipped.extend(read.skipped);
        self.unreadable |= read.unreadable;
        Ok(())
    }

    pub fn finish(self) -> Result<Written> {
        let Self { blocks, key, entries, chunks, skipped, unreadable } = self;
        let index = Index { blocks: blocks.list, chunks, entries };
        write_index_with(blocks.out, &index, blocks.at, key.as_ref())?;
        let mut written = Written { skipped, unreadable, ..Default::default() };
        index.entries.iter().for_each(|entry| written.add(entry.file_size()));
        Ok(written)
    }
}

/// What the list says about a block, apart from its place.
pub(crate) fn info(packed: &PackedBlock) -> BlockInfo {
    BlockInfo {
        offset: 0,
        packed_len: 0,
        raw_len: packed.raw_len,
        method: packed.method as u8,
        filters: Vec::new(),
        hash: packed.hash,
    }
}

pub(crate) fn compress(data: &[u8], mode: Mode, part: &Part) -> Result<PackedBlock> {
    let finished = Cell::new(0);
    let compress = || {
        compress_block(data, mode, &|bytes| {
            finished.set(finished.get() + bytes);
            part.done(finished.get(), data.len() as u64)
        })
    };
    // A block that crashes the compressor can still be stored as it is.
    catch_unwind(AssertUnwindSafe(compress)).unwrap_or_else(|_| Ok(store_block(data)))
}

struct Files {
    entries: Vec<Entry>,
    chunks: Vec<ChunkRef>,
    skipped: Vec<Skipped>,
    unreadable: bool,
}

fn read_files(
    scan: Scan,
    mut builder: BlockBuilder,
    emit: Emit<RawBlock>,
    stop: Stop,
) -> Result<Files> {
    let read = Cell::new(0);
    let mut emit = |block| emit(block, read.get());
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
    Ok(Files { entries, chunks, skipped, unreadable })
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
            let mut full = Full { left: left + 16 };
            let mut archive = Unfinished::new(&mut full, None).unwrap();
            let result = archive.add_files(scan, Known::default(), 0, &opts, &());
            let Err(Error::Io { source, .. }) = result else { panic!("not an error: {left}") };
            assert_eq!(source.kind(), io::ErrorKind::StorageFull);
        }
    }
}

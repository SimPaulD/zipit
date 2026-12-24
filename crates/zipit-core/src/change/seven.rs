//! `.7z`: a block is copied as it is, unless one of its files goes. Then the others are packed
//! again.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, Error as SevenError};

use super::{Kept, Plan, Shifted};
use crate::format::Entry;
use crate::other::parts::Parts;
use crate::other::problem;
use crate::other::seven::{SevenReader, skip};
use crate::scan::{FileKind, detect};
use crate::write::pipeline::{self, Emit};
use crate::write::seven::{How, Output, add_files, failed, finish, pack_data, push_large};
use crate::write::{Target, Written};
use crate::{Archive, Error, PackOptions, Progress, Result, go_on};

pub(super) fn rewrite(
    old: &Archive,
    plan: Plan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let reader = old.reader::<SevenReader>().ok_or(Error::NotAnArchive)?;
    let size = |kept: &Kept| old.entries().get(kept.entry).and_then(Entry::file_size);
    let before = plan.keep.iter().filter_map(size).fold(0, u64::saturating_add);
    let total = before.saturating_add(plan.add.total_bytes);
    let how = &How::new(opts);
    let mut archive = ArchiveWriter::new(Output(out)).map_err(failed)?;
    archive.set_encrypt_header(reader.header_password.is_some());

    let mut job =
        Job { reader, names: new_names(old, reader, &plan.keep), opts, how, done: 0, total };
    let mut written = Written::default();
    let mut blocks: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (number, file) in reader.archive.files.iter().enumerate() {
        let block = reader.archive.stream_map.file_block_index.get(number).copied().flatten();
        match block.filter(|_| file.has_stream) {
            Some(block) => blocks.entry(block).or_default().push(number),
            None => {
                let Some(entry) = job.entry(number) else { continue };
                archive.push_archive_entry::<File>(entry, None).map_err(failed)?;
                if job.is_listed(number) {
                    written.add((!file.is_directory).then_some(0));
                }
            }
        }
    }
    let mut partly = Vec::new();
    for (block, files) in blocks {
        // The library can't copy files without a checksum.
        let is_whole = |&file: &usize| {
            let has_crc = reader.archive.files.get(file).is_some_and(|file| file.has_crc);
            has_crc && job.names.get(file).is_some_and(Option::is_some)
        };
        if files.iter().all(is_whole) {
            job.copy(block, &files, &mut archive, progress)?;
            for &file in files.iter().filter(|&&file| job.is_listed(file)) {
                written.add(Some(job.size(file)));
            }
        } else if files.iter().any(|&file| job.stays(file)) {
            partly.push((block, files));
        }
    }
    job.pack_small(&partly, &mut archive, &mut written, progress)?;
    job.pack_large(&partly, &mut archive, &mut written, progress)?;

    let progress = &Shifted { before, total, progress };
    written.include(add_files(&mut archive, plan.add, how, progress)?);
    finish(archive, how)?;
    Ok(written)
}

/// For each file in the archive its name from now on, or `None` if it goes.
fn new_names(old: &Archive, reader: &SevenReader, keep: &[Kept]) -> Vec<Option<String>> {
    let mut paths = vec![None; old.entries().len()];
    for kept in keep {
        if let Some(path) = paths.get_mut(kept.entry) {
            *path = Some(&kept.path);
        }
    }
    let files = reader.archive.files.iter().zip(&reader.entries);
    let name = |(file, entry): (&ArchiveEntry, &Option<usize>)| {
        // It has no name that counts, or only tells programs to delete an older file.
        let Some(entry) = *entry else { return Some(file.name.clone()) };
        let path = paths.get(entry).copied().flatten()?;
        let is_new = old.entries().get(entry).is_some_and(|entry| entry.path != *path);
        Some(if is_new { path.clone() } else { file.name.clone() })
    };
    files.map(name).collect()
}

struct Job<'a> {
    reader: &'a SevenReader,
    names: Vec<Option<String>>,
    opts: &'a PackOptions,
    how: &'a How,
    /// How many bytes of the files are in the new archive, of how many.
    done: u64,
    total: u64,
}

/// Files that are packed together again.
struct Pieces {
    kind: FileKind,
    data: Vec<u8>,
    entries: Vec<ArchiveEntry>,
    ends: Vec<usize>,
}

impl Pieces {
    const NONE: Self =
        Self { kind: FileKind::Text, data: Vec::new(), entries: Vec::new(), ends: Vec::new() };
}

type Block = (usize, Vec<usize>);

impl Job<'_> {
    fn stays(&self, file: usize) -> bool {
        self.names.get(file).is_some_and(Option::is_some)
    }

    fn is_listed(&self, file: usize) -> bool {
        self.reader.entries.get(file).is_some_and(Option::is_some)
    }

    fn size(&self, file: usize) -> u64 {
        self.reader.archive.files.get(file).map_or(0, |file| file.size)
    }

    fn entry(&self, file: usize) -> Option<ArchiveEntry> {
        let name = self.names.get(file)?.clone()?;
        Some(ArchiveEntry { name, ..self.reader.archive.files.get(file)?.clone() })
    }

    fn copy(
        &mut self,
        block: usize,
        files: &[usize],
        archive: &mut ArchiveWriter<Output>,
        progress: &dyn Progress,
    ) -> Result<()> {
        let old = &self.reader.archive;
        let size = files.iter().map(|&file| self.size(file)).fold(0, u64::saturating_add);
        let first = old.stream_map.block_first_pack_stream_index().get(block).copied();
        let streams = old.blocks.get(block).map_or(0, |block| block.packed_streams().len());
        let packed = old.pack_sizes().iter().skip(first.unwrap_or(0)).take(streams);
        let packed = packed.fold(0, |sum: u64, size| sum.saturating_add(*size)).max(1);
        let mut source = Copying {
            parts: self.reader.parts.clone(),
            copied: 0,
            step: &|copied| {
                let part = u128::from(size) * u128::from(copied) / u128::from(packed);
                progress.working(self.done.saturating_add(part as u64), self.total);
                progress.cancelled()
            },
        };
        let mut names = files.iter().filter_map(|&file| self.names.get(file)?.clone());
        let name = |file: &ArchiveEntry| names.next().unwrap_or_else(|| file.name.clone());
        let result = archive.push_raw_block(old, block, &mut source, name).map(drop);
        go_on(progress)?;
        result.map_err(|e| match e {
            SevenError::Io(e, _) => problem(e),
            _ => Error::damaged("its list is wrong, or part of its data is missing"),
        })?;
        self.done = self.done.saturating_add(size);
        Ok(())
    }

    /// Unpacks these blocks. Those of `files` that stay, and are `large` or not, go to `each`.
    fn unpack(
        &self,
        (block, files): &Block,
        large: bool,
        progress: &dyn Progress,
        each: &mut dyn FnMut(ArchiveEntry, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let is_wanted =
            |&file: &usize| self.stays(file) && large == (self.size(file) > self.how.block);
        let mut left = files.iter().copied().filter(is_wanted).peekable();
        if left.peek().is_none() {
            return Ok(());
        }
        let mut parts = self.reader.parts.clone();
        let PackOptions { threads, memory_limit, .. } = *self.opts;
        let how = self.reader.how(*block, &mut parts, threads, memory_limit).map_err(problem)?;
        let password = self.opts.password.as_ref();
        self.reader.decode(*block, &mut parts, &how, password, &mut |file, data| {
            match left.next_if_eq(&file).and_then(|file| self.entry(file)) {
                Some(entry) => {
                    let name = entry.name.clone();
                    each(entry, data).map_err(|e| match e {
                        Error::Damaged(why) => Error::Damaged(format!("{name}: {why}")),
                        e => e,
                    })?;
                }
                None => skip(data, progress)?,
            }
            Ok(left.peek().is_some())
        })
    }

    /// Files that fit into a block of the new archive.
    fn pack_small(
        &mut self,
        blocks: &[Block],
        archive: &mut ArchiveWriter<Output>,
        written: &mut Written,
        progress: &dyn Progress,
    ) -> Result<()> {
        let mut packed_bytes = 0;
        let (this, before) = (&*self, self.done);
        let read = pipeline::run(
            (self.total, self.how.workers),
            &Shifted { before, total: self.total, progress },
            |emit, _| this.unpack_small(blocks, emit, progress),
            |pieces: Pieces, part| {
                let Pieces { kind, data, entries, ends } = pieces;
                pack_data(&data, entries, &ends, kind, this.how, part)
            },
            |(block, sizes), read| {
                packed_bytes += block.compressed_len() as u64;
                archive.push_prepared_block(block).map_err(failed)?;
                sizes.into_iter().for_each(|size| written.add(Some(size as u64)));
                progress.update(before.saturating_add(read), this.total, packed_bytes);
                Ok(())
            },
        )?;
        self.done = before.saturating_add(read);
        Ok(())
    }

    fn unpack_small(
        &self,
        blocks: &[Block],
        emit: Emit<Pieces>,
        progress: &dyn Progress,
    ) -> Result<u64> {
        let mut read = 0;
        for block in blocks {
            let mut pieces = Pieces::NONE;
            self.unpack(block, false, progress, &mut |entry, data| {
                let start = pieces.data.len();
                // The library fails if there is less.
                data.take(entry.size).read_to_end(&mut pieces.data).map_err(problem)?;
                let new = pieces.data.get(start..).unwrap_or_default();
                let kind = detect(new.get(..4096).unwrap_or(new));
                let is_full = pieces.data.len() as u64 > self.how.block;
                if start > 0 && (kind != pieces.kind || is_full) {
                    let data = pieces.data.split_off(start);
                    let full = std::mem::replace(&mut pieces, Pieces { data, ..Pieces::NONE });
                    read += start as u64;
                    emit(full, read)?;
                }
                pieces.kind = kind;
                pieces.ends.push(pieces.data.len());
                pieces.entries.push(entry);
                go_on(progress)
            })?;
            if !pieces.entries.is_empty() {
                read += pieces.data.len() as u64;
                emit(pieces, read)?;
            }
        }
        Ok(read)
    }

    /// The others go from one archive straight into the other.
    fn pack_large(
        &mut self,
        blocks: &[Block],
        archive: &mut ArchiveWriter<Output>,
        written: &mut Written,
        progress: &dyn Progress,
    ) -> Result<()> {
        let mut done = self.done;
        for block in blocks {
            // Looking at samples isn't possible here, but somebody else has done that.
            let coders = self.reader.archive.blocks.get(block.0).map(|block| &block.coders);
            let shrinks = coders.is_some_and(|coders| {
                let only_stored = [EncoderMethod::ID_COPY, EncoderMethod::ID_AES256_SHA256];
                coders.iter().any(|coder| !only_stored.contains(&coder.encoder_method_id()))
            });
            self.unpack(block, true, progress, &mut |entry, data| {
                let mut head = Vec::new();
                data.take(4096).read_to_end(&mut head).map_err(problem)?;
                let how = (self.how, detect(&head), shrinks);
                let place = (done, self.total);
                let data = io::Cursor::new(head).chain(data);
                let pushed = push_large(archive, entry, data, how, place, progress)?;
                let (size, packed) = pushed.map_err(problem)?;
                written.add(Some(size));
                done = done.saturating_add(size);
                progress.update(done, self.total, packed);
                Ok(())
            })?;
        }
        self.done = done;
        Ok(())
    }
}

/// Tells `step` how much was read. If that returns true, reading fails.
struct Copying<'a> {
    parts: Parts,
    copied: u64,
    step: &'a dyn Fn(u64) -> bool,
}

impl Read for Copying<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.parts.read(out)?;
        self.copied += n as u64;
        if (self.step)(self.copied) { Err(io::Error::other("cancelled")) } else { Ok(n) }
    }
}

impl Seek for Copying<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.parts.seek(to)
    }
}

//! `.zip`: files that stay are copied as they are, with everything that is known about them.

use std::io::{Read, Seek, SeekFrom};

use super::{Kept, Plan, Shifted};
use crate::format::Entry;
use crate::other::parts::Parts;
use crate::other::zip::{ZipReader, list_problem};
use crate::other::{fill, problem};
use crate::write::zip::{Container, TOO_LARGE, add_files, short};
use crate::write::{Target, Written};
use crate::{Archive, Error, PackOptions, Progress, Result, go_on, winfs};

const IN_LIST: usize = 46;
const BEFORE_DATA: usize = 30;
const NAME_IS_UTF8: u16 = 0x800;

pub(super) fn rewrite(
    old: &Archive,
    plan: Plan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let reader = old.reader::<ZipReader>().ok_or(Error::NotAnArchive)?;
    let size = |kept: &Kept| old.entries().get(kept.entry).and_then(Entry::file_size);
    let before: u64 = plan.keep.iter().filter_map(size).fold(0, u64::saturating_add);
    let total = before.saturating_add(plan.add.total_bytes);

    // The archive's own numbers. Those without an entry have no name that counts.
    let mut names: Vec<(usize, Option<&Kept>)> = Vec::with_capacity(plan.keep.len());
    for kept in &plan.keep {
        let number = reader.numbers.get(kept.entry).ok_or(Error::NotAnArchive)?;
        names.push((*number, Some(kept)));
    }
    names.extend(reader.nameless.iter().map(|&number| (number, None)));
    names.sort_unstable_by_key(|&(number, _)| number);

    let mut zip = Container::new(out);
    zip.comment = reader.archive.comment().to_vec();
    let mut source = Source { parts: reader.parts.clone(), room: reader.parts.len() };
    let (mut written, mut done) = (Written::default(), 0);
    for (number, kept) in names {
        go_on(progress)?;
        let entry = kept.and_then(|kept| old.entries().get(kept.entry));
        let new_name = kept.filter(|kept| entry.is_some_and(|entry| entry.path != kept.path));
        let raw = entry.and_then(Entry::file_size);
        let item = Item::read(reader, number, &mut source)?;
        let packed = item.packed.max(1);
        let step = |copied: u64, at: u64| {
            let part = u128::from(raw.unwrap_or(0)) * u128::from(copied);
            let part = part / u128::from(packed);
            progress.update(done + part as u64, total, at);
        };
        item.copy(new_name.map(|kept| &*kept.path), &mut source, &mut zip, progress, &step)?;
        done += raw.unwrap_or(0);
        if entry.is_some() {
            written.add(raw);
        }
    }
    let progress = &Shifted { before, total, progress };
    let password = opts.password.as_ref().map(|password| reader.password_bytes(password));
    let added =
        add_files(&mut zip, plan.add, opts, password.as_ref().map(|bytes| &bytes[..]), progress)?;
    zip.finish()?;
    written.include(added);
    Ok(written)
}

struct Source {
    parts: Parts,
    /// No honest archive has more data than it is long. In others, files share their data, and
    /// a small archive would become a huge one.
    room: u64,
}

impl Source {
    fn exactly(&mut self, at: u64, len: usize) -> Result<Vec<u8>> {
        let mut data = vec![0; len];
        self.parts.seek(SeekFrom::Start(at)).map_err(problem)?;
        match fill(&mut self.parts, &mut data).map_err(problem)? {
            n if n == len => Ok(data),
            _ => Err(Error::damaged("its list is wrong")),
        }
    }
}

fn number(bytes: &[u8], at: usize) -> u16 {
    bytes.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn set(bytes: &mut [u8], at: usize, new: &[u8]) {
    bytes[at..at + new.len()].copy_from_slice(new);
}

/// What the archive says about a file, in the list and before its data.
struct Item {
    list: Vec<u8>,
    name: Vec<u8>,
    extra: Vec<u8>,
    comment: Vec<u8>,
    start: Vec<u8>,
    start_extra: Vec<u8>,
    data_at: u64,
    size: u64,
    packed: u64,
    crc: u32,
}

impl Item {
    fn read(reader: &ZipReader, number_in_list: usize, source: &mut Source) -> Result<Self> {
        let file = reader.archive.by_index_data(number_in_list).map_err(list_problem)?;
        let (list_at, start_at) = (file.central_header_start(), file.header_start());
        let list = source.exactly(list_at, IN_LIST)?;
        let start = source.exactly(start_at, BEFORE_DATA)?;
        if !list.starts_with(b"PK\x01\x02") || !start.starts_with(b"PK\x03\x04") {
            return Err(Error::damaged("its list is wrong"));
        }
        let [name, extra, comment] = [28, 30, 32].map(|at| usize::from(number(&list, at)));
        let mut rest = source.exactly(list_at + IN_LIST as u64, name + extra + comment)?;
        let comment = rest.split_off(name + extra);
        let extra = rest.split_off(name);
        let [skip, len] = [26, 28].map(|at| usize::from(number(&start, at)));
        let start_extra = source.exactly(start_at + (BEFORE_DATA + skip) as u64, len)?;
        let data_at = start_at + (BEFORE_DATA + skip + len) as u64;
        let crc = [list[16], list[17], list[18], list[19]];
        Ok(Self {
            list,
            name: rest,
            extra,
            comment,
            start,
            start_extra,
            data_at,
            size: file.size(),
            packed: file.compressed_size(),
            crc: u32::from_le_bytes(crc),
        })
    }

    fn rename(&mut self, path: &str) -> Result<()> {
        /// They repeat a name or a comment, with a checksum of what they belong to.
        const UNICODE_NAME: u16 = 0x7075;
        const UNICODE_COMMENT: u16 = 0x6375;
        if path.len() >= usize::from(u16::MAX) {
            return Err(Error::BadName(path.to_owned()));
        }
        let is_dir = self.name.ends_with(b"/") || self.name.ends_with(b"\\");
        self.name = [path, if is_dir { "/" } else { "" }].concat().into_bytes();
        let mut others = vec![UNICODE_NAME];
        let flags = number(&self.list, 8);
        if !path.is_ascii() && flags & NAME_IS_UTF8 == 0 {
            // The mark is about both.
            if !self.comment.is_ascii() && str::from_utf8(&self.comment).is_err() {
                let comment = winfs::from_oem(&self.comment);
                let end = comment.floor_char_boundary(u16::MAX.into());
                self.comment = comment.as_bytes()[..end].to_vec();
                others.push(UNICODE_COMMENT);
            }
            set(&mut self.list, 8, &(flags | NAME_IS_UTF8).to_le_bytes());
            let flags = number(&self.start, 6) | NAME_IS_UTF8;
            set(&mut self.start, 6, &flags.to_le_bytes());
        }
        self.extra = without(&self.extra, &others);
        self.start_extra = without(&self.start_extra, &others);
        Ok(())
    }

    fn copy(
        mut self,
        path: Option<&str>,
        source: &mut Source,
        zip: &mut Container,
        progress: &dyn Progress,
        step: &dyn Fn(u64, u64),
    ) -> Result<()> {
        if let Some(path) = path {
            self.rename(path)?;
        }
        let at = zip.at;
        let len = |bytes: &[u8]| (bytes.len() as u16).to_le_bytes();
        set(&mut self.start, 26, &len(&self.name));
        set(&mut self.start, 28, &len(&self.start_extra));
        zip.put(&[&self.start[..], &self.name, &self.start_extra].concat())?;
        self.copy_data(source, zip, progress, step)?;
        self.put_sizes_behind(zip)?;

        self.list_numbers(at);
        set(&mut self.list, 28, &len(&self.name));
        set(&mut self.list, 30, &len(&self.extra));
        set(&mut self.list, 32, &len(&self.comment));
        zip.list.extend([&self.list[..], &self.name, &self.extra, &self.comment].concat());
        zip.count += 1;
        Ok(())
    }

    fn copy_data(
        &self,
        source: &mut Source,
        zip: &mut Container,
        progress: &dyn Progress,
        step: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let overlap = || Error::damaged("its files share their data");
        source.room = source.room.checked_sub(self.packed).ok_or_else(overlap)?;
        source.parts.seek(SeekFrom::Start(self.data_at)).map_err(problem)?;
        let mut buffer = vec![0; self.packed.min(1 << 20) as usize];
        let mut copied = 0;
        while copied < self.packed {
            go_on(progress)?;
            let most = (self.packed - copied).min(buffer.len() as u64) as usize;
            let n = source.parts.read(&mut buffer[..most]).map_err(problem)?;
            if n == 0 {
                return Err(Error::damaged("part of its data is missing"));
            }
            zip.put(&buffer[..n])?;
            copied += n as u64;
            step(copied, zip.at);
        }
        Ok(())
    }

    /// Programs that can't go back write the sizes after the data. There they have 64 bits if
    /// they have them before it.
    fn put_sizes_behind(&self, zip: &mut Container) -> Result<()> {
        const SIZES_FOLLOW: u16 = 8;
        if number(&self.start, 6) & SIZES_FOLLOW == 0 {
            return Ok(());
        }
        let is_long = fields(&self.start_extra).any(|(id, _)| id == LONG_NUMBERS)
            || self.size.max(self.packed) >= TOO_LARGE.into();
        let sizes = [self.packed, self.size];
        let sizes = match is_long {
            true => sizes.map(u64::to_le_bytes).concat(),
            false => sizes.map(short).concat(),
        };
        zip.put(&[b"PK\x07\x08", &self.crc.to_le_bytes()[..], &sizes].concat())
    }

    /// Says where the file begins now. Numbers above 32 bits are in a field of their own.
    fn list_numbers(&mut self, at: u64) {
        let is_long = |bytes: &[u8]| bytes == TOO_LARGE.to_le_bytes();
        let mut long = Vec::new();
        for (place, size) in [(24, self.size), (20, self.packed)] {
            if is_long(&self.list[place..place + 4]) {
                long.extend(size.to_le_bytes());
            }
        }
        if at >= TOO_LARGE.into() {
            long.extend(at.to_le_bytes());
        }
        set(&mut self.list, 34, &[0; 2]);
        set(&mut self.list, 42, &short(at));
        if !long.is_empty() || fields(&self.extra).any(|(id, _)| id == LONG_NUMBERS) {
            self.extra = without(&self.extra, &[LONG_NUMBERS]);
        }
        if !long.is_empty() {
            let field = [LONG_NUMBERS, long.len() as u16].map(u16::to_le_bytes).concat();
            self.extra = [&field[..], &long, &self.extra].concat();
        }
    }
}

const LONG_NUMBERS: u16 = 1;

/// The number of each extra field, and all of its bytes.
fn fields(extra: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut rest = extra;
    std::iter::from_fn(move || {
        let len = 4 + usize::from(number(rest, 2));
        let (field, after) = rest.split_at_checked(len)?;
        rest = after;
        Some((number(field, 0), field))
    })
}

fn without(extra: &[u8], ids: &[u16]) -> Vec<u8> {
    let kept = fields(extra).filter(|(id, _)| !ids.contains(id));
    kept.flat_map(|(_, field)| field).copied().collect()
}

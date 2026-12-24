//! `.tar`: what stays is copied with its owner, its rights and everything else that stands
//! before the data. A compressed one is compressed again as a whole.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

use super::{Kept, Plan};
use crate::format::Entry;
use crate::other::parts::Parts;
use crate::other::tar::{Decompressed, TarReader, decompressed};
use crate::other::{NO_END, fill, problem, tidy};
use crate::write::tar::{BLOCK, Stream, old_header, record, set_sum, write_after};
use crate::write::{Target, Written};
use crate::{Archive, Error, Kind, PackOptions, Progress, Result};

pub(super) fn rewrite(
    old: &Archive,
    plan: Plan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    let reader = old.reader::<TarReader>().ok_or(Error::NotAnArchive)?;
    let size = |kept: &Kept| old.entries().get(kept.entry).and_then(Entry::file_size);
    let mut written = Written::default();
    plan.keep.iter().for_each(|kept| written.add(size(kept)));
    let jobs = Jobs::new(old, reader, &plan.keep)?;
    let mut keep = |stream: &mut Stream| {
        let data = if reader.kind == Kind::Tar {
            Data::Plain(reader.parts.clone())
        } else {
            let data = decompressed(&reader.parts, reader.kind, opts.memory_limit, progress, false);
            Data::Packed(data?)
        };
        jobs.copy(Members { data, at: 0 }, stream)
    };
    let added = write_after(written.raw_bytes, &mut keep, plan.add, out, opts, progress)?;
    written.include(added);
    Ok(written)
}

/// What to do with a file, a folder or a link of the old archive.
enum Job<'a> {
    /// Copy it, if it has a new name with that.
    Copy(Option<&'a str>),
    /// The original of this hard link has another name now.
    Link(Option<&'a str>, &'a str),
}

/// By where the header is. What isn't in here is left out.
struct Jobs<'a>(HashMap<u64, Job<'a>>);

impl<'a> Jobs<'a> {
    fn new(old: &Archive, reader: &TarReader, keep: &'a [Kept]) -> Result<Self> {
        let layout = &reader.layout;
        let mut jobs: HashMap<_, _> =
            layout.nameless.iter().map(|&at| (at, Job::Copy(None))).collect();
        // Under which name the data of a header will be there. Links to it come later.
        let mut originals: HashMap<u64, &str> = HashMap::new();
        let mut sorted = Vec::with_capacity(keep.len());
        for kept in keep {
            let missing = Error::NotAnArchive;
            let place = layout.places.get(kept.entry).ok_or(missing)?;
            sorted.push((place.header, place.source, kept));
        }
        sorted.sort_unstable_by_key(|&(header, ..)| header);
        for (header, source, kept) in sorted {
            let old_name = old.entries().get(kept.entry).map(|entry| &*entry.path);
            let new_name = Some(&*kept.path).filter(|path| old_name != Some(path));
            let Some(source) = source.filter(|&source| source != header) else {
                originals.insert(header, &kept.path);
                jobs.insert(header, Job::Copy(new_name));
                continue;
            };
            match originals.get(&source) {
                Some(original) => drop(jobs.insert(header, Job::Link(new_name, original))),
                // The original goes, so the first link gets the data.
                None => {
                    originals.insert(source, &kept.path);
                    jobs.insert(source, Job::Copy(Some(&kept.path)));
                }
            }
        }
        Ok(Self(jobs))
    }

    fn copy(&self, mut members: Members, stream: &mut Stream) -> Result<()> {
        while let Some(mut member) = members.next()? {
            let size = member.size;
            match self.0.get(&member.at) {
                None => {
                    members.skip(size)?;
                    continue;
                }
                Some(Job::Copy(None)) => {}
                Some(&Job::Copy(Some(path))) => member.rename(Some(path), None),
                Some(&Job::Link(path, original)) => {
                    if path.is_some() || member.link() != original {
                        member.rename(path, Some(original));
                    }
                }
            }
            stream.put(&member.bytes())?;
            stream.copy(&mut members.data, size)?;
            members.at += size;
        }
        Ok(())
    }
}

enum Data<'a> {
    Plain(Parts),
    Packed(Decompressed<'a>),
}

impl Read for Data<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(data) => data.read(buffer),
            Self::Packed(data) => data.read(buffer),
        }
    }
}

struct Members<'a> {
    data: Data<'a>,
    at: u64,
}

type Block = [u8; BLOCK];

struct Member {
    /// What describes it: the kind of each, its header and its text.
    before: Vec<(u8, Block, Vec<u8>)>,
    header: Block,
    /// More about files with holes.
    holes: Vec<u8>,
    /// Where the header was.
    at: u64,
    /// Of the data that follows, up to the next header.
    size: u64,
}

const RECORDS: u8 = b'x';
const LONG_NAME: u8 = b'L';
const LONG_LINK: u8 = b'K';

impl Members<'_> {
    fn block(&mut self) -> Result<Option<Block>> {
        let mut block = [0; BLOCK];
        match fill(&mut self.data, &mut block).map_err(problem)? {
            0 => Ok(None),
            BLOCK => {
                self.at += BLOCK as u64;
                Ok(Some(block))
            }
            _ => Err(Error::damaged(NO_END)),
        }
    }

    fn next(&mut self) -> Result<Option<Member>> {
        /// Most bytes that may describe a single file.
        const LONGEST: u64 = 16 << 20;
        let mut before = Vec::new();
        loop {
            let at = self.at;
            let Some(header) = self.block()?.filter(|block| block.iter().any(|&b| b != 0)) else {
                return Ok(None);
            };
            let old = tar::Header::from_byte_slice(&header);
            let size = old.entry_size().map_err(problem)?;
            let kind = header[156];
            if matches!(kind, RECORDS | LONG_NAME | LONG_LINK) {
                if size > LONGEST {
                    return Err(Error::damaged("a name in it is far too long"));
                }
                let mut text = vec![0; (size as usize).next_multiple_of(BLOCK)];
                if fill(&mut self.data, &mut text).map_err(problem)? < text.len() {
                    return Err(Error::damaged(NO_END));
                }
                self.at += text.len() as u64;
                text.truncate(size as usize);
                before.push((kind, header, text));
                continue;
            }
            let mut holes = Vec::new();
            let mut has_more = kind == b'S' && header[482] == 1;
            while has_more {
                let block = self.block()?.ok_or_else(|| Error::damaged(NO_END))?;
                has_more = block[504] == 1;
                holes.extend(block);
            }
            let mut member = Member { before, header, holes, at, size };
            let real = member.records().into_iter().find(|(key, _)| key == b"size");
            let real = real.and_then(|(_, size)| str::from_utf8(&size).ok()?.parse().ok());
            let size = real.unwrap_or(size).checked_next_multiple_of(BLOCK as u64);
            member.size = size.ok_or_else(|| Error::damaged("a size in it is impossible"))?;
            return Ok(Some(member));
        }
    }

    fn skip(&mut self, size: u64) -> Result<()> {
        let skipped = match &mut self.data {
            Data::Plain(parts) => {
                let by = i64::try_from(size).map_err(|_| Error::damaged(NO_END))?;
                parts.seek(SeekFrom::Current(by)).map(|_| size)
            }
            Data::Packed(data) => io::copy(&mut data.take(size), &mut io::sink()),
        };
        self.at += size;
        // A missing end is noticed when the next header is read.
        skipped.map(drop).map_err(problem)
    }
}

impl Member {
    /// `key` and `value` of everything that didn't fit into the header.
    fn records(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut records = Vec::new();
        for (_, _, text) in self.before.iter().filter(|(kind, ..)| *kind == RECORDS) {
            let mut rest = &text[..];
            while let Some(space) = rest.iter().position(|&byte| byte == b' ') {
                let len = str::from_utf8(&rest[..space]).ok().and_then(|len| len.parse().ok());
                let Some(len) = len.filter(|len| (space + 2..=rest.len()).contains(len)) else {
                    break;
                };
                let line = &rest[space + 1..len - 1];
                if let Some(at) = line.iter().position(|&byte| byte == b'=') {
                    records.push((line[..at].to_vec(), line[at + 1..].to_vec()));
                }
                rest = &rest[len..];
            }
        }
        records
    }

    /// The name of the original, if this is a hard link.
    fn link(&self) -> String {
        let long = self.before.iter().find(|(kind, ..)| *kind == LONG_LINK);
        let record = self.records().into_iter().find(|(key, _)| key == b"linkpath");
        let name = match (long, record) {
            (Some((_, _, text)), _) => text.clone(),
            (_, Some((_, value))) => value,
            _ => self.header[157..257].to_vec(),
        };
        let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
        tidy(&crate::other::tar::text(name))
    }

    /// Changes only these names, and keeps everything else that is known.
    fn rename(&mut self, path: Option<&str>, link: Option<&str>) {
        const PREFIX: std::ops::Range<usize> = 345..500;
        let is_dir = self.header[156] == b'5';
        let path = path.map(|path| if is_dir { format!("{path}/") } else { path.to_owned() });
        let mut records = self.records();
        // Tells that names have no known letters, but the new ones do.
        records.retain(|(key, _)| key != b"hdrcharset");
        let names =
            [(path.as_deref(), "path", LONG_NAME, 0..100), (link, "linkpath", LONG_LINK, 157..257)];
        for (name, key, long, place) in names {
            let Some(name) = name else { continue };
            records.retain(|(old, _)| old != key.as_bytes());
            self.before.retain(|(kind, ..)| *kind != long);
            if name.len() > place.len() || !name.is_ascii() {
                records.push((key.into(), name.into()));
            }
            let end = name.floor_char_boundary(place.len());
            let field = &mut self.header[place];
            field.fill(0);
            field[..end].copy_from_slice(&name.as_bytes()[..end]);
        }
        if path.is_some() && self.header[257..263] == *b"ustar\0" {
            self.header[PREFIX].fill(0);
        }
        set_sum(&mut self.header);
        self.before.retain(|(kind, ..)| *kind != RECORDS);
        if !records.is_empty() {
            let lines = records.iter().flat_map(|(key, value)| record(key, value));
            let lines: Vec<u8> = lines.collect();
            let header = old_header("PaxHeaders/x", RECORDS, "", lines.len() as u64, 0, 0o644);
            self.before.push((RECORDS, header, lines));
        }
    }

    /// Everything up to the data.
    fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (_, header, text) in &self.before {
            bytes.extend(header);
            bytes.extend(text);
            bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
        }
        [&bytes[..], &self.header, &self.holes].concat()
    }
}

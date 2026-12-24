//! `.wim`, images of Windows itself.
//!
//! An image has a list of files, which refer to their content by its SHA-1. So files with the
//! same content are stored once, even if they are in different images.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read, Seek, SeekFrom};

use sha1::{Digest, Sha1};

use super::iso::join;
use super::lzx::{Lzx, xpress};
use super::parts::Parts;
use super::{
    CUT, LONGEST_PATH, List, NO_DATE, NOT_ON_WINDOWS, Opened, Password, Reader, Run, in_parallel,
    memory_limit, problem,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on, winfs};

type Hash = [u8; 20];

/// A part of the file, which may be compressed.
#[derive(Clone, Copy)]
struct Resource {
    at: u64,
    packed: u64,
    size: u64,
    flags: u8,
}

impl Resource {
    const LEN: usize = 24;
    const IS_LIST: u8 = 2;
    const IS_COMPRESSED: u8 = 4;

    fn parse(bytes: &[u8]) -> Result<Self> {
        let packed = u64_at(bytes, 0)?;
        Ok(Self {
            at: u64_at(bytes, 8)?,
            packed: packed & ((1 << 56) - 1),
            size: u64_at(bytes, 16)?,
            flags: (packed >> 56) as u8,
        })
    }
}

fn damaged() -> Error {
    Error::damaged(CUT)
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    bytes.get(at..).and_then(|rest| rest.first_chunk()).copied().ok_or_else(damaged)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    number(bytes, at).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    number(bytes, at).map(u32::from_le_bytes)
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    number(bytes, at).map(u64::from_le_bytes)
}

#[derive(Clone, Copy)]
enum Method {
    None,
    Xpress,
    Lzx,
}

struct WimReader {
    parts: Parts,
    method: Method,
    /// How much is compressed at once.
    chunk: usize,
    /// In the order of the entries.
    files: Vec<(usize, Hash)>,
    contents: HashMap<Hash, Resource>,
}

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    const HEADER: usize = 208;
    const IS_COMPRESSED: u32 = 2;
    const XPRESS: u32 = 0x2_0000;
    const LZX: u32 = 0x4_0000;
    let mut header = [0; HEADER];
    parts.read_exact(&mut header).map_err(problem)?;
    let (version, flags) = (u32_at(&header, 12)?, u32_at(&header, 16)?);
    let method = match flags & (IS_COMPRESSED | XPRESS | LZX) {
        _ if version >> 8 != 0x10d => return Err(Error::NotSupported("this kind of .wim".into())),
        flags if flags & IS_COMPRESSED == 0 => Method::None,
        flags if flags & XPRESS != 0 => Method::Xpress,
        flags if flags & LZX != 0 => Method::Lzx,
        _ => return Err(Error::NotSupported("this kind of .wim".into())),
    };
    if u16_at(&header, 42)? > 1 {
        return Err(Error::NotSupported("a .wim that is one of several".into()));
    }
    let chunk = u32_at(&header, 20)? as usize;
    let is_possible = match method {
        Method::None => true,
        Method::Xpress => (1 << 12..=1 << 16).contains(&chunk) && chunk.is_power_of_two(),
        Method::Lzx => (1 << 15..=1 << 21).contains(&chunk) && chunk.is_power_of_two(),
    };
    if !is_possible {
        return Err(damaged());
    }
    let mut reader =
        WimReader { parts, method, chunk, files: Vec::new(), contents: HashMap::new() };
    let lists = reader.read_table(Resource::parse(&header[48..])?)?;
    let mut list = List::new();
    for (number, &(resource, hash)) in lists.iter().enumerate() {
        let bytes = reader.read_all(resource, hash)?;
        let folder = if lists.len() > 1 { (number + 1).to_string() } else { String::new() };
        let mut image = Image { bytes: &bytes, list: &mut list, reader: &mut reader };
        image.read(folder, progress)?;
    }
    list.find_link_types();
    Ok(Opened {
        size: None,
        entries: list.entries,
        left_out: list.left_out,
        locked: false,
        reader: Box::new(reader),
    })
}

impl WimReader {
    /// Reads where everything is, and returns the lists of files.
    fn read_table(&mut self, table: Resource) -> Result<Vec<(Resource, Hash)>> {
        const LINE: usize = Resource::LEN + 26;
        let end = table.at.checked_add(table.size);
        if table.flags & Resource::IS_COMPRESSED != 0
            || table.packed != table.size
            || end.is_none_or(|end| end > self.parts.len())
        {
            return Err(damaged());
        }
        if table.size > memory_limit() / 4 {
            return Err(Error::NotEnoughMemory);
        }
        let mut lists = Vec::new();
        self.parts.seek(SeekFrom::Start(table.at)).map_err(problem)?;
        for _ in 0..table.size / LINE as u64 {
            let mut line = [0; LINE];
            self.parts.read_exact(&mut line).map_err(problem)?;
            let (resource, hash) = (Resource::parse(&line)?, number(&line, LINE - 20)?);
            if resource.flags & Resource::IS_LIST != 0 {
                lists.push((resource, hash));
            } else {
                self.contents.insert(hash, resource);
            }
        }
        Ok(lists)
    }

    fn content(&self, resource: Resource, hash: Hash) -> Result<Content<'_>> {
        let is_compressed = resource.flags & Resource::IS_COMPRESSED != 0;
        let end = resource.at.checked_add(resource.packed);
        if end.is_none_or(|end| end > self.parts.len())
            || !is_compressed && resource.packed != resource.size
            || is_compressed && matches!(self.method, Method::None)
        {
            return Err(damaged());
        }
        let chunks = resource.size.div_ceil(self.chunk.max(1) as u64);
        // Where each chunk starts, except for the first one.
        let step = if resource.size > u32::MAX.into() { 8 } else { 4 };
        let table = if is_compressed { chunks.saturating_sub(1).saturating_mul(step) } else { 0 };
        let data_len = resource.packed.checked_sub(table).ok_or_else(damaged)?;
        Ok(Content {
            reader: self,
            table: self.parts.clone(),
            data: self.parts.clone(),
            resource,
            is_compressed,
            step,
            data_at: resource.at + table,
            data_len,
            number: 0,
            start: 0,
            done: 0,
            piece: Vec::new(),
            used: 0,
            sum: Sha1::new(),
            hash,
        })
    }

    fn read_all(&self, resource: Resource, hash: Hash) -> Result<Vec<u8>> {
        if resource.size > memory_limit() / 2 {
            return Err(Error::NotEnoughMemory);
        }
        let mut bytes = Vec::new();
        self.content(resource, hash)?.read_to_end(&mut bytes).map_err(problem)?;
        Ok(bytes)
    }
}

impl Reader for WimReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let mut contents: BTreeMap<_, (Hash, Resource, Vec<usize>)> = BTreeMap::new();
        for &entry in wanted {
            let at = self.files.binary_search_by_key(&entry, |file| file.0);
            let hash = at.ok().and_then(|at| self.files.get(at)).map(|file| file.1);
            let Some(hash) = hash else { continue };
            // Empty files have no content.
            let Some(&resource) = self.contents.get(&hash) else {
                run.deliver(&[entry], &mut io::empty())?;
                continue;
            };
            let same = contents.entry((resource.at, hash)).or_insert((hash, resource, vec![]));
            same.2.push(entry);
        }
        let contents: Vec<_> = contents.into_values().collect();
        in_parallel(
            run.threads.min(contents.len()),
            &contents,
            || (),
            |(), (hash, resource, entries)| match self.content(*resource, *hash) {
                Ok(mut content) => run.deliver(entries, &mut content),
                Err(Error::Damaged(why)) => run.fail(entries, &why),
                Err(e) => Err(e),
            },
        )
    }
}

/// Reads a resource and compares its hash at the end.
struct Content<'a> {
    reader: &'a WimReader,
    table: Parts,
    data: Parts,
    resource: Resource,
    is_compressed: bool,
    /// How long a number in the table is.
    step: u64,
    /// Where the first chunk is, and how long all are together.
    data_at: u64,
    data_len: u64,
    /// The next chunk, and where it starts.
    number: u64,
    start: u64,
    /// How much was read before the current piece.
    done: u64,
    piece: Vec<u8>,
    used: usize,
    sum: Sha1,
    hash: Hash,
}

impl Content<'_> {
    fn load(&mut self) -> io::Result<()> {
        const PIECE: usize = 256 << 10;
        let wrong = || io::Error::other("a block makes no sense");
        let left = self.resource.size - self.done;
        let size = if self.is_compressed { self.reader.chunk } else { PIECE };
        let size = left.min(size as u64) as usize;
        let len = if !self.is_compressed {
            size as u64
        } else if left == size as u64 {
            self.data_len.checked_sub(self.start).ok_or_else(wrong)?
        } else {
            let mut end = [0; 8];
            let step = self.step as usize;
            self.table.seek(SeekFrom::Start(self.resource.at + self.number * self.step))?;
            self.table.read_exact(&mut end[..step])?;
            u64::from_le_bytes(end).checked_sub(self.start).ok_or_else(wrong)?
        };
        if len > size as u64 || self.start + len > self.data_len {
            return Err(wrong());
        }
        let mut data = vec![0; len as usize];
        self.data.seek(SeekFrom::Start(self.data_at + self.start))?;
        self.data.read_exact(&mut data)?;
        (self.number, self.start) = (self.number + 1, self.start + len);
        // What doesn't get smaller is stored as it is.
        let unpacked = match self.reader.method {
            _ if data.len() == size => Ok(data),
            Method::Xpress => xpress(&data, size),
            _ => {
                let lzx = Lzx::new(self.reader.chunk.ilog2(), true);
                lzx.ok_or_else(wrong)?.next(&data, size)
            }
        };
        self.piece = unpacked.map_err(|_| wrong())?;
        self.sum.update(&self.piece);
        (self.used, self.done) = (0, self.done + self.piece.len() as u64);
        Ok(())
    }
}

impl Read for Content<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.used == self.piece.len() {
            if self.done == self.resource.size {
                let sum: Hash = self.sum.clone().finalize().into();
                let is_right = sum == self.hash;
                return if is_right { Ok(0) } else { Err(io::Error::other("its hash is wrong")) };
            }
            self.load()?;
        }
        let rest = &self.piece[self.used..];
        let n = rest.len().min(buffer.len());
        buffer[..n].copy_from_slice(&rest[..n]);
        self.used += n;
        Ok(n)
    }
}

/// The list of one image.
struct Image<'a> {
    bytes: &'a [u8],
    list: &'a mut List,
    reader: &'a mut WimReader,
}

impl Image<'_> {
    fn read(&mut self, folder: String, progress: &dyn Progress) -> Result<()> {
        // First comes what is only for the security of Windows, then the line of the root.
        let root = u64::from(u32_at(self.bytes, 0)?).max(8).next_multiple_of(8);
        let Some(root) = Line::parse(self.bytes, root)? else { return Ok(()) };
        if !folder.is_empty() {
            self.list.add(root.entry(folder.clone()))?;
        }
        let mut seen = BTreeSet::new();
        let mut left = Vec::new();
        if root.inside > 0 {
            left.push((folder, root.inside));
        }
        // In a good image, the lists don't overlap.
        let mut room = self.bytes.len() as u64;
        while let Some((path, at)) = left.pop() {
            go_on(progress)?;
            let result = if seen.insert(at) {
                self.folder(&path, at, &mut left, &mut room)
            } else {
                Err(damaged())
            };
            match result {
                // The others may still be good.
                Err(Error::Damaged(_)) if !path.is_empty() => self.list.leave_out(&path, CUT)?,
                result => result?,
            }
        }
        Ok(())
    }

    fn folder(
        &mut self,
        folder: &str,
        mut at: u64,
        left: &mut Vec<(String, u64)>,
        room: &mut u64,
    ) -> Result<()> {
        while let Some(line) = Line::parse(self.bytes, at)? {
            *room = room.checked_sub(line.len).ok_or_else(damaged)?;
            at += line.len;
            let path = join(folder, &line.name).ok_or_else(damaged)?;
            self.item(path, line, left)?;
        }
        Ok(())
    }

    fn item(&mut self, path: String, line: Line, left: &mut Vec<(String, u64)>) -> Result<()> {
        const DIR: u32 = 0x10;
        const IS_LINK: u32 = 0x400;
        let mut entry = line.entry(path);
        if line.attributes & IS_LINK != 0 {
            let target = match (line.tag, self.reader.contents.get(&line.hash)) {
                (SYMBOLIC | JUNCTION, Some(&resource)) if resource.size <= LONGEST_PATH * 3 => {
                    let data = self.reader.read_all(resource, line.hash)?;
                    link_target(&data, line.tag == SYMBOLIC)
                }
                _ => None,
            };
            let Some(target) = target else {
                return self.list.leave_out(&entry.path, NOT_ON_WINDOWS);
            };
            entry.kind = EntryKind::Link { target, is_dir: line.attributes & DIR != 0 };
            self.list.add(entry)?;
        } else if line.attributes & DIR != 0 {
            if line.inside > 0 {
                left.push((entry.path.clone(), line.inside));
            }
            self.list.add(entry)?;
        } else {
            let size = match self.reader.contents.get(&line.hash) {
                Some(resource) => resource.size,
                None if line.hash == [0; 20] => 0,
                None => return self.list.leave_out(&entry.path, "its content is missing"),
            };
            entry.kind = EntryKind::File { size, runs: Vec::new() };
            self.reader.files.push((self.list.add(entry)?, line.hash));
        }
        Ok(())
    }
}

/// One file or folder in a list.
struct Line {
    /// With everything up to the next line.
    len: u64,
    name: String,
    attributes: u32,
    /// Where the list of this folder is, or zero.
    inside: u64,
    modified: u64,
    hash: Hash,
    /// What kind of link it is.
    tag: u32,
}

impl Line {
    /// `None` at the end of a list.
    fn parse(bytes: &[u8], at: u64) -> Result<Option<Self>> {
        const START: usize = 102;
        let line = usize::try_from(at).ok().and_then(|at| bytes.get(at..)).ok_or_else(damaged)?;
        let len = u64_at(line, 0)?;
        if len <= 8 {
            return Ok(None);
        }
        let name_len = usize::from(u16_at(line, 100)?);
        let name = line.get(START..).and_then(|rest| rest.get(..name_len)).ok_or_else(damaged)?;
        let mut hash = number(line, 64)?;
        let mut len = len.checked_next_multiple_of(8).ok_or_else(damaged)?;
        // Other streams of the same file. The one without a name is the content.
        for _ in 0..u16_at(line, 96)? {
            let at = usize::try_from(len).map_err(|_| damaged())?;
            let stream = line.get(at..).ok_or_else(damaged)?;
            if u16_at(stream, 36)? == 0 && hash == [0; 20] {
                hash = number(stream, 16)?;
            }
            let stream_len = u64_at(stream, 0)?.max(1).checked_next_multiple_of(8);
            len = stream_len.and_then(|more| len.checked_add(more)).ok_or_else(damaged)?;
        }
        Ok(Some(Self {
            len,
            name: utf16(name),
            attributes: u32_at(line, 8)?,
            inside: u64_at(line, 16)?,
            modified: u64_at(line, 56)?,
            hash,
            tag: u32_at(line, 88)?,
        }))
    }

    /// As a folder.
    fn entry(&self, path: String) -> Entry {
        Entry {
            path,
            kind: EntryKind::Dir,
            modified_ns: Some(self.modified)
                .filter(|&date| date > 0)
                .and_then(winfs::file_time_to_ns)
                .unwrap_or(NO_DATE),
            readonly: self.attributes & winfs::READONLY != 0,
            hidden: self.attributes & winfs::HIDDEN != 0,
        }
    }
}

fn utf16(text: &[u8]) -> String {
    let (letters, _) = text.as_chunks();
    let letters: Vec<_> = letters.iter().map(|&two| u16::from_le_bytes(two)).collect();
    String::from_utf16_lossy(&letters)
}

const SYMBOLIC: u32 = 0xa000_000c;
const JUNCTION: u32 = 0xa000_0003;

/// The content of a link has two names of the target, the second one for people to read.
fn link_target(data: &[u8], is_symbolic: bool) -> Option<String> {
    let names = data.get(if is_symbolic { 12 } else { 8 }..)?;
    let name = |at: usize| {
        let (from, len) = (u16_at(data, at).ok()?, u16_at(data, at + 2).ok()?);
        let name = names.get(from.into()..)?.get(..len.into())?;
        Some(utf16(name)).filter(|name| !name.is_empty())
    };
    name(4).or_else(|| name(0).map(|name| name.trim_start_matches(r"\??\").to_owned()))
}

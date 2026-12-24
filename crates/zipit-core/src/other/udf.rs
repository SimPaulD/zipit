//! UDF, the list of files on DVDs, Blu-ray discs and most images for Windows.
//!
//! Every part of it starts with a tag that says what it is and has a checksum.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};

use super::iso::{Extent, Extents, Found, NO_NAME, join, utc_ns};
use super::parts::Parts;
use super::{CUT, LONGEST_PATH, NO_DATE, NOT_ON_WINDOWS, NOT_READABLE_YET, fill, problem};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on};

/// What a tag says.
mod id {
    pub const ANCHOR: u16 = 2;
    pub const PARTITION: u16 = 5;
    pub const VOLUME: u16 = 6;
    pub const END: u16 = 8;
    pub const FILES: u16 = 256;
    pub const NAME: u16 = 257;
    pub const MORE_PLACES: u16 = 258;
    pub const FILE: u16 = 261;
    pub const NEW_FILE: u16 = 266;
}

/// Adds everything in the image to `found`.
pub(super) fn list(parts: &mut Parts, found: &mut Found, progress: &dyn Progress) -> Result<()> {
    let mut disc = Disc::open(parts, found)?;
    let root = disc.root()?;
    let mut left = vec![(String::new(), root.extents)];
    while let Some((path, list)) = left.pop() {
        go_on(progress)?;
        match disc.folder(&path, &list, &mut left) {
            // The others may still be good.
            Err(Error::Damaged(_)) if !path.is_empty() => {
                disc.found.list.leave_out(&path, CUT)?;
            }
            result => result?,
        }
    }
    Ok(())
}

fn damaged() -> Error {
    Error::damaged(CUT)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let two = bytes.get(at..).and_then(|rest| rest.first_chunk());
    two.map(|two| u16::from_le_bytes(*two)).ok_or_else(damaged)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let four = bytes.get(at..).and_then(|rest| rest.first_chunk());
    four.map(|four| u32::from_le_bytes(*four)).ok_or_else(damaged)
}

/// Checks the tag of a part, and returns what it is.
fn check(bytes: &[u8]) -> Result<u16> {
    let (tag, rest) = bytes.split_at_checked(16).ok_or_else(damaged)?;
    let sum = tag.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)).wrapping_sub(tag[4]);
    let covered = rest.get(..u16_at(tag, 10)?.into()).ok_or_else(damaged)?;
    let id = u16_at(tag, 0)?;
    if id == 0 || sum != tag[4] || crc16(covered) != u16_at(tag, 8)? {
        return Err(damaged());
    }
    Ok(id)
}

fn crc16(data: &[u8]) -> u16 {
    const TABLE: [u16; 256] = {
        let mut table = [0; 256];
        let mut at = 0;
        while at < 256 {
            let mut crc = (at as u16) << 8;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 };
                bit += 1;
            }
            table[at] = crc;
            at += 1;
        }
        table
    };
    data.iter().fold(0, |crc, &byte| crc << 8 ^ TABLE[usize::from((crc >> 8) as u8 ^ byte)])
}

/// The number of a partition in the volume's own list, and of a block in it.
#[derive(Clone, Copy)]
struct Place {
    partition: u16,
    block: u32,
}

impl Place {
    /// From a "long" place: the length, the block and the partition.
    fn parse(bytes: &[u8], at: usize) -> Result<Self> {
        Ok(Self { block: u32_at(bytes, at + 4)?, partition: u16_at(bytes, at + 8)? })
    }
}

enum Partition {
    /// Its first block in the image.
    Plain(u32),
    /// Is itself a file, with only the lists of files.
    Lists(Vec<Extent>),
}

struct Disc<'a> {
    parts: &'a mut Parts,
    found: &'a mut Found,
    block: u32,
    partitions: Vec<Partition>,
    /// What describes the root.
    files: Place,
}

/// What the image says about a file, apart from its name.
struct Node {
    /// In the image, which is the same for every name of the same file.
    at: u64,
    kind: u8,
    size: u64,
    modified_ns: i64,
    extents: Vec<Extent>,
}

impl<'a> Disc<'a> {
    fn open(parts: &'a mut Parts, found: &'a mut Found) -> Result<Self> {
        let mut disc = Self {
            parts,
            found,
            block: 0,
            partitions: vec![],
            files: Place { partition: 0, block: 0 },
        };
        let anchor = disc.anchor()?;
        // The second list is a copy of the first.
        for at in [16, 24] {
            let (len, start) = (u32_at(&anchor, at)?, u32_at(&anchor, at + 4)?);
            match disc.volume(start, len / disc.block) {
                Err(Error::Damaged(_)) => {}
                result => return result.map(|()| disc),
            }
        }
        Err(damaged())
    }

    /// Finds the only part with a fixed place, and by it the size of blocks.
    fn anchor(&mut self) -> Result<Vec<u8>> {
        for block in [2048, 512, 4096] {
            let last = (self.parts.len() / u64::from(block)).saturating_sub(1);
            for number in [256, last, last.saturating_sub(256)] {
                self.block = block;
                let at = number * u64::from(block);
                let Ok((id::ANCHOR, anchor)) = self.read(at) else { continue };
                if u64::from(u32_at(&anchor, 12)?) == number {
                    return Ok(anchor);
                }
            }
        }
        Err(damaged())
    }

    /// Reads one block with a tag.
    fn read(&mut self, at: u64) -> Result<(u16, Vec<u8>)> {
        let mut block = vec![0; self.block as usize];
        self.parts.seek(SeekFrom::Start(at)).map_err(problem)?;
        self.parts.read_exact(&mut block).map_err(problem)?;
        Ok((check(&block)?, block))
    }

    /// Reads what the volume consists of.
    fn volume(&mut self, start: u32, count: u32) -> Result<()> {
        const MOST: u32 = 256;
        let mut volume: Option<Vec<u8>> = None;
        let mut starts: Vec<(u16, u32, u32)> = Vec::new();
        for number in 0..count.min(MOST) {
            let at = (u64::from(start) + u64::from(number)) * u64::from(self.block);
            let (id, bytes) = match self.read(at) {
                Err(Error::Damaged(_)) => continue,
                read => read?,
            };
            // Of several with the same purpose, the one with the highest number counts.
            let version = u32_at(&bytes, 16)?;
            match id {
                id::END => break,
                id::PARTITION => {
                    starts.push((u16_at(&bytes, 22)?, version, u32_at(&bytes, 188)?));
                }
                id::VOLUME => {
                    let before = volume.as_ref().map(|volume| u32_at(volume, 16)).transpose()?;
                    if before.is_none_or(|before| before <= version) {
                        volume = Some(bytes);
                    }
                }
                _ => {}
            }
        }
        let volume = volume.ok_or_else(damaged)?;
        if u32_at(&volume, 212)? != self.block {
            return Err(damaged());
        }
        starts.sort_unstable();
        let start = |number: u16| {
            let start = starts.iter().rfind(|start| start.0 == number);
            start.map(|start| start.2).ok_or_else(damaged)
        };
        self.partitions.clear();
        let mut lists = None;
        let mut maps = volume.get(440..).ok_or_else(damaged)?;
        for number in 0..u32_at(&volume, 268)? {
            let len = usize::from(*maps.get(1).ok_or_else(damaged)?).max(1);
            let map = maps.get(..len).ok_or_else(damaged)?;
            maps = &maps[len..];
            self.partitions.push(Partition::Plain(match (map[0], map.get(5..28)) {
                (1, _) => start(u16_at(map, 4)?)?,
                (2, Some(b"*UDF Metadata Partition")) => {
                    lists = Some((number as usize, u32_at(map, 40)?, u32_at(map, 44)?));
                    start(u16_at(map, 38)?)?
                }
                // Discs that were written bit by bit.
                _ => return Err(Error::NotSupported("this kind of disc image".into())),
            }));
        }
        if let Some((number, block, copy)) = lists {
            let partition = number as u16;
            let file = match self.node(Place { partition, block }) {
                Err(Error::Damaged(_)) => self.node(Place { partition, block: copy })?,
                file => file?,
            };
            self.partitions[number] = Partition::Lists(file.extents);
        }
        self.files = Place::parse(&volume, 248)?;
        Ok(())
    }

    fn root(&mut self) -> Result<Node> {
        let at = self.position(self.files)?;
        let (id::FILES, files) = self.read(at)? else { return Err(damaged()) };
        let root = self.node(Place::parse(&files, 400)?)?;
        if root.kind != Node::FOLDER {
            return Err(damaged());
        }
        self.found.is_new_folder(root.at);
        Ok(root)
    }

    /// Where this is in the image. It may be in several places.
    fn locate(&self, place: Place, len: u64, out: &mut Vec<Extent>) -> Result<()> {
        let mut skip = u64::from(place.block) * u64::from(self.block);
        let lists = match self.partitions.get(usize::from(place.partition)).ok_or_else(damaged)? {
            Partition::Plain(start) => {
                let at = u64::from(*start) * u64::from(self.block) + skip;
                out.push(Extent { at: Some(at), len });
                return Ok(());
            }
            Partition::Lists(extents) => extents,
        };
        let mut left = len;
        for extent in lists {
            if skip >= extent.len {
                skip -= extent.len;
                continue;
            }
            let len = left.min(extent.len - skip);
            out.push(Extent { at: extent.at.map(|at| at + skip), len });
            (left, skip) = (left - len, 0);
            if left == 0 {
                return Ok(());
            }
        }
        Err(damaged())
    }

    /// Where this block is in the image.
    fn position(&self, place: Place) -> Result<u64> {
        let mut extents = Vec::new();
        self.locate(place, self.block.into(), &mut extents)?;
        match extents[..] {
            [Extent { at: Some(at), .. }] => Ok(at),
            _ => Err(damaged()),
        }
    }

    fn node(&mut self, place: Place) -> Result<Node> {
        let at = self.position(place)?;
        let (id, bytes) = self.read(at)?;
        let (modified_at, lens_at) = match id {
            id::FILE => (84, 168),
            id::NEW_FILE => (92, 208),
            _ => return Err(damaged()),
        };
        let size = u64::from(u32_at(&bytes, 60)?) << 32 | u64::from(u32_at(&bytes, 56)?);
        let start = lens_at + 8 + u32_at(&bytes, lens_at)? as usize;
        let len = u32_at(&bytes, lens_at + 4)? as usize;
        let places = bytes.get(start..).and_then(|rest| rest.get(..len)).ok_or_else(damaged)?;
        let extents = match u16_at(&bytes, 34)? & 7 {
            how @ (0 | 1) => self.extents(place.partition, places.to_vec(), how == 1, size)?,
            // The data itself.
            3 => {
                vec![Extent { at: Some(at + start as u64), len: size.min(len as u64) }]
            }
            _ => return Err(Error::damaged(NOT_READABLE_YET)),
        };
        let modified_ns = date(&bytes[modified_at..modified_at + 12]).unwrap_or(NO_DATE);
        Ok(Node { at, kind: bytes[27], size, modified_ns, extents })
    }

    /// Reads the places of a file, up to its size.
    fn extents(
        &mut self,
        partition: u16,
        mut places: Vec<u8>,
        has_partition: bool,
        mut left: u64,
    ) -> Result<Vec<Extent>> {
        let mut extents = Vec::new();
        let mut lists = BTreeSet::new();
        let step = if has_partition { 16 } else { 8 };
        let mut at = 0;
        while left > 0 && at + step <= places.len() {
            let len = u32_at(&places, at)?;
            let place = match has_partition {
                true => Place::parse(&places, at)?,
                false => Place { partition, block: u32_at(&places, at + 4)? },
            };
            at += step;
            let (kind, len) = (len >> 30, u64::from(len & 0x3fff_ffff).min(left));
            match kind {
                _ if len == 0 => break,
                0 => self.locate(place, len, &mut extents)?,
                // Nothing was written there.
                1 | 2 => extents.push(Extent { at: None, len }),
                _ => {
                    // The list goes on there.
                    let position = self.position(place)?;
                    self.found.take_room(self.block.into())?;
                    let (id::MORE_PLACES, more) = self.read(position)? else {
                        return Err(damaged());
                    };
                    if !lists.insert(position) {
                        return Err(damaged());
                    }
                    let len = u32_at(&more, 20)? as usize;
                    let more = more[24..].get(..len).ok_or_else(damaged)?;
                    (places, at) = (more.to_vec(), 0);
                    continue;
                }
            }
            left -= len;
        }
        Ok(extents)
    }

    fn folder(
        &mut self,
        folder: &str,
        list: &[Extent],
        left: &mut Vec<(String, Vec<Extent>)>,
    ) -> Result<()> {
        let mut own = self.parts.clone();
        let mut list = Extents::new(&mut own, list);
        loop {
            const START: usize = 38;
            let mut bytes = vec![0; START];
            match fill(&mut list, &mut bytes).map_err(problem)? {
                0 => return Ok(()),
                START => {}
                _ => return Err(damaged()),
            }
            let skip = START + usize::from(u16_at(&bytes, 36)?);
            let end = skip + usize::from(bytes[19]);
            bytes.resize(end.next_multiple_of(4), 0);
            self.found.take_room(bytes.len() as u64)?;
            list.read_exact(&mut bytes[START..]).map_err(problem)?;
            if check(&bytes)? != id::NAME {
                return Err(damaged());
            }
            let flags = bytes[18];
            if flags & (DELETED | PARENT) == 0 {
                self.item(folder, &bytes[skip..end], flags, Place::parse(&bytes, 20)?, left)?;
            }
        }
    }

    fn item(
        &mut self,
        folder: &str,
        name: &[u8],
        flags: u8,
        place: Place,
        left: &mut Vec<(String, Vec<Extent>)>,
    ) -> Result<()> {
        let Some(path) = text(name).and_then(|name| join(folder, &name)) else {
            return self.found.list.leave_out(&(folder.to_owned() + "/?"), NO_NAME);
        };
        let node = match self.node(place) {
            Err(Error::Damaged(why)) => return self.found.list.leave_out(&path, &why),
            node => node?,
        };
        let mut entry = Entry {
            path,
            kind: EntryKind::Dir,
            modified_ns: node.modified_ns,
            readonly: false,
            hidden: flags & HIDDEN != 0,
        };
        match node.kind {
            Node::FOLDER => {
                let path = entry.path.clone();
                if self.found.folder(entry, node.at)? {
                    left.push((path, node.extents));
                }
                Ok(())
            }
            Node::LINK => {
                let mut target = Vec::new();
                let mut data = Extents::new(self.parts, &node.extents).take(LONGEST_PATH);
                data.read_to_end(&mut target).map_err(problem)?;
                let Some(target) = link_target(&target) else {
                    return self.found.list.leave_out(&entry.path, CUT);
                };
                entry.kind = EntryKind::Link { target, is_dir: false };
                self.found.list.add(entry)?;
                Ok(())
            }
            // Devices, pipes and sockets.
            6 | 7 | 9 | 10 => self.found.list.leave_out(&entry.path, NOT_ON_WINDOWS),
            _ => self.found.file(entry, node.size, node.extents),
        }
    }
}

impl Node {
    const FOLDER: u8 = 4;
    const LINK: u8 = 12;
}

const HIDDEN: u8 = 1;
const DELETED: u8 = 4;
const PARENT: u8 = 8;

/// The first byte says how many bits a letter has.
fn text(name: &[u8]) -> Option<String> {
    match name {
        [8, name @ ..] => Some(name.iter().map(|&byte| char::from(byte)).collect()),
        [16, name @ ..] => {
            let (letters, _) = name.as_chunks();
            let letters: Vec<_> = letters.iter().map(|&two| u16::from_be_bytes(two)).collect();
            Some(String::from_utf16_lossy(&letters))
        }
        _ => None,
    }
}

fn link_target(mut parts: &[u8]) -> Option<String> {
    let mut target = String::new();
    while let [kind, len, _, _, rest @ ..] = parts {
        let (name, after) = rest.split_at_checked((*len).into())?;
        if !matches!(target.chars().last(), None | Some('/')) {
            target.push('/');
        }
        match kind {
            1 | 2 => target = "/".into(),
            3 => target.push_str(".."),
            4 => target.push('.'),
            _ => target.push_str(&text(name)?),
        }
        parts = after;
    }
    Some(target)
}

/// The time zone, the year, and one byte each for everything from the month to millionths
/// of a second.
fn date(date: &[u8]) -> Option<i64> {
    const UNKNOWN_ZONE: i16 = -2047;
    let &[zone_a, zone_b, year_a, year_b, month, day, hour, minute, second, a, b, c] = date else {
        return None;
    };
    // The upper 4 bits are the type.
    let zone = (i16::from_le_bytes([zone_a, zone_b]) << 4) >> 4;
    let ahead = if zone == UNKNOWN_ZONE { 0 } else { zone.into() };
    let year = i16::from_le_bytes([year_a, year_b]).into();
    let ns = utc_ns((year, month, day), (hour, minute, second), ahead)?;
    let parts = [a, b, c].map(i64::from);
    let micros = parts[0] * 10_000 + parts[1] * 100 + parts[2];
    ns.checked_add(micros.min(999_999) * 1000)
}

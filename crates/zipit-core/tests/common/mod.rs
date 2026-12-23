//! Shared by the integration tests; each test file uses only some of it.
#![allow(dead_code)]

use std::fs::{self, File};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use zipit_core::format::{Index, read_index};
use zipit_core::{Mode, PackOptions, Progress, pack};
use zipit_testkit::noise;

/// `a.txt` and `sub/c.txt` share the text block; `sub/b.bin` has one of its own.
pub fn tiny_tree(root: &Path) {
    fs::create_dir_all(root.join("sub/empty")).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();
    fs::write(root.join("sub/b.bin"), noise("b", 300_000)).unwrap();
    fs::write(root.join("sub/c.txt"), "more text").unwrap();
}

pub fn pack_to(input: &Path, out: &Path, mode: Mode) {
    let report = pack(&[input.to_path_buf()], out, &PackOptions::new(mode), &()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

pub fn index_of(archive: &Path) -> Index {
    read_index(&mut File::open(archive).unwrap()).unwrap()
}

pub fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// Reports "cancelled" once `update` has been called.
#[derive(Default)]
pub struct CancelSoon(AtomicU32);

impl Progress for CancelSoon {
    fn update(&self, _: u64, _: u64, _: u64) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
}

/// Reports "cancelled" from this moment on.
pub struct CancelAt(pub Instant);

impl Progress for CancelAt {
    fn update(&self, _: u64, _: u64, _: u64) {}
    fn cancelled(&self) -> bool {
        Instant::now() >= self.0
    }
}

/// Writes tar files byte by byte, also ones no program would make.
#[derive(Default)]
pub struct Tar(pub Vec<u8>);

impl Tar {
    /// `kind` is `0` for a file, `1` for a hard link, `2` for a symbolic link, `5` for a
    /// folder.
    pub fn add(&mut self, name: &str, kind: u8, link: &str, data: &[u8]) -> &mut Self {
        let mut header = [0u8; 512];
        let mut put = |at: usize, text: &[u8]| header[at..at + text.len()].copy_from_slice(text);
        put(0, &name.as_bytes()[..name.len().min(100)]);
        put(100, b"0000644\0");
        put(124, format!("{:011o}\0", data.len()).as_bytes());
        put(136, format!("{:011o}\0", zipit_testkit::SMALL_TREE_DATE.as_secs()).as_bytes());
        put(148, b"        ");
        put(156, &[kind]);
        put(157, link.as_bytes());
        put(257, b"ustar\x0000");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        self.0.extend(header);
        self.0.extend(data);
        self.0.resize(self.0.len().next_multiple_of(512), 0);
        self
    }

    pub fn file(&mut self, name: &str, data: &[u8]) -> &mut Self {
        self.add(name, b'0', "", data)
    }

    pub fn end(&self) -> Vec<u8> {
        [&self.0[..], &[0; 1024]].concat()
    }

    /// The same files, but every header has this in the place of `ustar\x0000`.
    pub fn marked(&self, mark: &[u8; 8]) -> Self {
        let mut tar = self.0.clone();
        let mut at = 0;
        while at < tar.len() {
            let header = &mut tar[at..at + 512];
            header[257..265].copy_from_slice(mark);
            header[148..156].fill(b' ');
            let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
            header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            let size = str::from_utf8(&header[124..135]).unwrap();
            at += 512 + usize::from_str_radix(size, 8).unwrap().next_multiple_of(512);
        }
        Self(tar)
    }
}

pub fn gz(data: &[u8]) -> Vec<u8> {
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut packed, data).unwrap();
    packed.finish().unwrap()
}

/// One file for [`Zip`], as MS-DOS programs stored it.
pub struct ZipFile<'a> {
    pub name: &'a [u8],
    pub data: &'a [u8],
    /// 0 stores, 8 is Deflate.
    pub method: u16,
    pub flags: u16,
    /// What it claims to hold.
    pub size: Option<u32>,
    pub crc: Option<u32>,
    pub extra: &'a [u8],
    /// 0 is MS-DOS, 3 is Unix.
    pub system: u8,
    pub attributes: u32,
    /// In the format of MS-DOS.
    pub date: (u16, u16),
}

impl Default for ZipFile<'_> {
    fn default() -> Self {
        let date = (0x5264, 0x28c4); // 2021-03-04 05:06:08
        let (name, data, extra): (&[u8], &[u8], &[u8]) = (b"", b"", b"");
        let (size, crc) = (None, None);
        Self { name, data, method: 0, flags: 0, size, crc, extra, system: 0, attributes: 0, date }
    }
}

/// Writes zip files byte by byte, also ones no program would make.
#[derive(Default)]
pub struct Zip {
    pub files: Vec<u8>,
    list: Vec<u8>,
    count: u16,
}

impl Zip {
    pub fn add(&mut self, file: &ZipFile) -> &mut Self {
        let at = self.files.len() as u32;
        let packed = if file.method == 8 {
            let mut packed =
                flate2::write::DeflateEncoder::new(vec![], flate2::Compression::fast());
            std::io::Write::write_all(&mut packed, file.data).unwrap();
            packed.finish().unwrap()
        } else {
            file.data.to_vec()
        };
        let common = Self::common(file, packed.len());
        self.files.extend([b"PK\x03\x04", &common[..], file.name, &packed].concat());
        self.list(file, packed.len(), at)
    }

    /// Adds a file to the list whose data is at `at`.
    pub fn list(&mut self, file: &ZipFile, packed: usize, at: u32) -> &mut Self {
        let mut common = Self::common(file, packed);
        common[24..].copy_from_slice(&(file.extra.len() as u16).to_le_bytes());
        self.list.extend([b"PK\x01\x02", &[20, file.system][..], &common, &[0; 6]].concat());
        self.list.extend([file.attributes.to_le_bytes(), at.to_le_bytes()].concat());
        self.list.extend([file.name, file.extra].concat());
        self.count += 1;
        self
    }

    fn common(file: &ZipFile, packed: usize) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(file.data);
        let numbers = [20, file.flags, file.method, file.date.1, file.date.0];
        let mut header: Vec<u8> = numbers.iter().flat_map(|n: &u16| n.to_le_bytes()).collect();
        header.extend(file.crc.unwrap_or(crc.sum()).to_le_bytes());
        header.extend((packed as u32).to_le_bytes());
        header.extend(file.size.unwrap_or(file.data.len() as u32).to_le_bytes());
        header.extend([(file.name.len() as u16).to_le_bytes(), [0; 2]].concat());
        header
    }

    /// `disk` is the number of the last part, if it is split.
    pub fn end(&self, disk: u16) -> Vec<u8> {
        let mut end = [&self.files[..], &self.list, b"PK\x05\x06"].concat();
        end.extend([disk, disk, self.count, self.count].iter().flat_map(|n| n.to_le_bytes()));
        end.extend(
            [self.list.len() as u32, self.files.len() as u32].map(u32::to_le_bytes).concat(),
        );
        end.extend([0; 2]);
        end
    }
}

/// A `.7z` with one block, written byte by byte.
pub struct SevenZip<'a> {
    /// The method's number and its settings.
    pub method: (&'a [u8], &'a [u8]),
    pub packed: &'a [u8],
    /// The files in the block, with their sizes.
    pub files: &'a [(&'a str, u64)],
    /// Files without data; `true` means that extracting should delete them.
    pub empty: &'a [(&'a str, bool)],
}

impl SevenZip<'_> {
    pub fn bytes(&self) -> Vec<u8> {
        let number = |n: u64| [&[0xff], &n.to_le_bytes()[..]].concat();
        let bits = |bits: Vec<bool>| -> Vec<u8> {
            let byte = |bits: &[bool]| {
                (0..8).map(|i| u8::from(bits.get(i) == Some(&true)) << (7 - i)).sum()
            };
            bits.chunks(8).map(byte).collect()
        };
        let property =
            |id: u8, data: Vec<u8>| [&[id][..], &number(data.len() as u64), &data].concat();
        let (id, settings) = self.method;
        let total = self.files.iter().map(|(_, size)| size).sum();
        let mut header = vec![1, 4, 6, 0, 1, 9];
        header.extend([&number(self.packed.len() as u64)[..], &[0]].concat());
        header.extend([7, 11, 1, 0, 1, id.len() as u8 | 0x20]);
        header
            .extend([id, &[settings.len() as u8], settings, &[12], &number(total), &[0]].concat());
        header.extend([&[8, 13][..], &number(self.files.len() as u64), &[9]].concat());
        for (_, size) in &self.files[..self.files.len() - 1] {
            header.extend(number(*size));
        }
        header.extend([0, 0, 5]);
        header.extend(number((self.files.len() + self.empty.len()) as u64));
        if !self.empty.is_empty() {
            let is_empty = self.files.iter().map(|_| false).chain(self.empty.iter().map(|_| true));
            header.extend(property(14, bits(is_empty.collect())));
            header.extend(property(15, bits(self.empty.iter().map(|_| true).collect())));
            header.extend(property(16, bits(self.empty.iter().map(|&(_, anti)| anti).collect())));
        }
        let names =
            self.files.iter().map(|(name, _)| name).chain(self.empty.iter().map(|(name, _)| name));
        let names =
            names.flat_map(|name| name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        header.extend(property(17, [0].into_iter().chain(names).collect()));
        header.extend([0, 0]);
        let crc = |data: &[u8]| {
            let mut crc = flate2::Crc::new();
            crc.update(data);
            crc.sum().to_le_bytes()
        };
        let sizes = [self.packed.len() as u64, header.len() as u64].map(u64::to_le_bytes).concat();
        let start = [&sizes[..], &crc(&header)].concat();
        [b"7z\xbc\xaf\x27\x1c\0\x04", &crc(&start)[..], &start, self.packed, &header].concat()
    }
}

//! Shared by the integration tests; each test file uses only some of it.
#![allow(dead_code)]

use std::fs::{self, File};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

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

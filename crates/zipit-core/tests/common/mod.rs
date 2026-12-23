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

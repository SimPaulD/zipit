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
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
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

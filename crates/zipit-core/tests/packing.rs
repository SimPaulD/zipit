mod common;

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::*;
use zipit_core::{Error, Mode, PackOptions, Progress, pack};
use zipit_testkit::noise;

#[test]
fn packs_a_tree_into_a_valid_archive() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    let report = pack(&[src], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
    assert_eq!((report.files, report.raw_bytes), (3, 300_014));
    assert_eq!(report.packed_bytes, fs::metadata(&out).unwrap().len());
    let mut paths: Vec<_> = index_of(&out).entries.into_iter().map(|e| e.path).collect();
    paths.sort();
    assert_eq!(paths, ["a.txt", "sub", "sub/b.bin", "sub/c.txt", "sub/empty"]);
}

#[test]
fn same_input_gives_identical_archives() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    fs::write(src.join("big"), noise("big", 30_000_000)).unwrap();
    let archives = [1, 8].map(|threads| {
        let out = dir.path().join(format!("{threads}.zipit"));
        let opts = PackOptions { threads, ..PackOptions::new(Mode::Fast) };
        pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        fs::read(out).unwrap()
    });
    assert!(archives[0] == archives[1]);
}

#[test]
fn does_not_pack_itself() {
    let dir = tempfile::tempdir().unwrap();
    tiny_tree(dir.path());
    let out = dir.path().join("out.zipit");
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    for _ in 0..2 {
        let report = pack(&[dir.path().to_path_buf()], &out, &opts, &()).unwrap();
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        assert_eq!(report.files, 3);
        assert!(index_of(&out).entries.iter().all(|e| !e.path.contains("zipit")));
    }
}

#[test]
fn names_that_only_look_alike_are_both_packed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    for name in ["k\u{131}\u{15f}.txt", "ki\u{15f}.txt", "yedeki.zipit"] {
        fs::write(src.join(name), name).unwrap();
    }
    // Differs from `yedeki.zipit` only by the Turkish i without a dot.
    let out = src.join("yedek\u{131}.zipit");
    pack_to(&src, &out, Mode::Fast);
    assert_eq!(index_of(&out).entries.len(), 3);
}

#[test]
fn a_locked_file_is_skipped_and_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    let locked = src.join("sub/c.txt");
    let _hold = OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
    let report = pack(&[src], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
    let skipped: Vec<&PathBuf> = report.skipped.iter().map(|s| &s.path).collect();
    assert_eq!(skipped, [&locked]);
    assert_eq!(report.files, 2);
    let index = index_of(&out);
    assert!(index.entries.iter().all(|e| e.path != "sub/c.txt"));
    assert!(index.entries.iter().any(|e| e.path == "a.txt"));
}

#[test]
fn an_existing_archive_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    fs::write(&out, "precious").unwrap();
    let result = pack(std::slice::from_ref(&src), &out, &PackOptions::new(Mode::Fast), &());
    assert!(matches!(result, Err(Error::OutputExists(p)) if p == out));
    assert_eq!(fs::read(&out).unwrap(), b"precious");
    let opts = PackOptions { overwrite: true, ..PackOptions::new(Mode::Fast) };
    pack(&[src], &out, &opts, &()).unwrap();
    assert_eq!(index_of(&out).entries.len(), 5);
}

#[test]
fn cancelling_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    fs::write(src.join("big"), noise("big", 30_000_000)).unwrap();
    let out = dir.path().join("a.zipit");
    let result = pack(&[src], &out, &PackOptions::new(Mode::Fast), &CancelSoon::default());
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(listing(dir.path()), ["src"]);
}

#[test]
fn an_empty_folder_can_be_packed() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    fs::create_dir(&src).unwrap();
    pack_to(&src, &out, Mode::Fast);
    assert_eq!(index_of(&out), Default::default());
}

#[test]
fn no_inputs_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = pack(&[], &dir.path().join("a.zipit"), &PackOptions::new(Mode::Fast), &());
    assert!(matches!(result, Err(Error::NothingToPack)));
}

#[test]
fn cancelling_does_not_wait_for_a_whole_max_block() {
    struct CancelAfter(Instant);
    impl Progress for CancelAfter {
        fn cancelled(&self) -> bool {
            self.0.elapsed() > Duration::from_millis(500)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("log.txt");
    // Varied text keeps Max busy for far longer than the limit below.
    let line = |i: u64| format!("{:x} player {} entered zone {}\n", i * i * 7919, i % 97, i % 31);
    fs::write(&src, (0..1_200_000).map(line).collect::<String>()).unwrap();
    let start = Instant::now();
    let out = dir.path().join("a.zipit");
    let result = pack(&[src], &out, &PackOptions::new(Mode::Max), &CancelAfter(start));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    assert_eq!(listing(dir.path()), ["log.txt"]);
}

#[test]
fn an_output_folder_that_does_not_exist_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("nope/a.zipit"));
    tiny_tree(&src);
    match pack(&[src], &out, &PackOptions::new(Mode::Fast), &()) {
        Err(Error::Io { path, .. }) => assert!(path.starts_with(dir.path().join("nope"))),
        other => panic!("{other:?}"),
    }
}

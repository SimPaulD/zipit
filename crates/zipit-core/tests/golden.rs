//! Archives made by the first version must open forever.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use zipit_core::{
    Archive, ExtractOptions, Mode, PackOptions, Password, extract, pack, test_archive,
};
use zipit_testkit::{noise, set_modified};

const FILES: [&str; 5] =
    ["notes.txt", "tool.exe", "pictures/noise.png", "twice/copy of notes.txt", "日本語/ünï.txt"];
const PASSWORD: &str = "pä55 ț🔑";
const MODES: [Mode; 3] = [Mode::Fast, Mode::Balanced, Mode::Max];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn archive_of(mode: Mode) -> PathBuf {
    fixtures().join(format!("v1-{mode:?}.zipit").to_lowercase())
}

fn locked() -> PathBuf {
    fixtures().join("v1-password.zipit")
}

/// 2020-02-02 02:02:02
fn date() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_580_608_922)
}

#[test]
fn version_1_archives_still_open() {
    let mut methods = Vec::new();
    for mode in MODES {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let archive = Archive::open(&archive_of(mode)).unwrap();
        assert!(test_archive(&archive, &()).unwrap().is_empty());
        let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        assert_eq!((report.files, report.skipped.len()), (5, 0));
        for name in FILES {
            let want = fs::read(fixtures().join("v1-tree").join(name)).unwrap();
            assert!(fs::read(dest.join(name)).unwrap() == want, "{mode:?}: {name}");
            assert_eq!(fs::metadata(dest.join(name)).unwrap().modified().unwrap(), date());
        }
        methods.extend(index_of(&archive_of(mode)).blocks.iter().map(|b| b.method));
    }
    methods.sort();
    methods.dedup();
    assert_eq!(methods, [0, 1, 2], "the archives should cover every method");
}

#[test]
fn version_1_archives_with_a_password_still_open() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let password = Password::new(PASSWORD.into());
    let archive = Archive::open_with(&locked(), Some(&password), &()).unwrap();
    let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
    assert_eq!((report.files, report.skipped.len()), (5, 0));
    for name in FILES {
        let want = fs::read(fixtures().join("v1-tree").join(name)).unwrap();
        assert!(fs::read(dest.join(name)).unwrap() == want, "{name}");
        assert_eq!(fs::metadata(dest.join(name)).unwrap().modified().unwrap(), date());
    }
}

/// Made once, for version 1. Never run this again.
#[test]
#[ignore = "writes into the source folder"]
fn make_the_one_with_a_password() {
    let dir = tempfile::tempdir().unwrap();
    // Git doesn't keep the dates.
    for name in FILES {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(fixtures().join("v1-tree").join(name), &path).unwrap();
        set_modified(&path, date());
    }
    let inputs = ["notes.txt", "tool.exe", "pictures", "twice", "日本語"];
    let inputs = inputs.map(|name| dir.path().join(name));
    let password = Some(Password::new(PASSWORD.into()));
    let opts = PackOptions { password, ..PackOptions::new(Mode::Balanced) };
    pack(&inputs, &locked(), &opts, &()).unwrap();
}

/// Made once, for version 1. Never run this again for existing files.
#[test]
#[ignore = "writes into the source folder"]
fn make_fixtures() {
    let tree = fixtures().join("v1-tree");
    let notes: String =
        (0..400).map(|i| format!("{i}: note {} of {}\n", i * i % 97, i % 7)).collect();
    // Records with slowly changing fields, which LZMA packs better than zstd.
    let records = (0..6000u32).flat_map(|i| [i.to_le_bytes(), (i / 3 * 40).to_le_bytes()].concat());
    let contents = [
        notes.clone().into_bytes(),
        b"MZ".iter().copied().chain(records).collect(),
        [b"\x89PNG".to_vec(), noise("png", 3000)].concat(),
        notes.into_bytes(),
        "日本語".into(),
    ];
    assert!(!tree.exists(), "the fixtures exist already");
    for (name, data) in FILES.iter().zip(contents) {
        let path = tree.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        set_modified(&path, date());
    }
    for mode in MODES {
        pack_to(&tree, &archive_of(mode), mode);
    }
}

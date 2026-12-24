//! Archives in several parts.

mod common;

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;
use zipit_core::{
    Archive, Error, ExtractOptions, Mode, PackKind, PackOptions, PackReport, Password, Result,
    extract, pack, test_archive,
};
use zipit_testkit::compare_trees;

fn options(out: &Path, size: u64) -> PackOptions {
    let kind = PackKind::from_name(out).unwrap();
    PackOptions { kind, split: Some(size), ..PackOptions::new(Mode::Fast) }
}

fn pack_split(src: &Path, out: &Path, size: u64) -> Result<PackReport> {
    pack(&[src.to_path_buf()], out, &options(out, size), &())
}

fn replace(src: &Path, out: &Path, size: u64) -> Result<PackReport> {
    let opts = PackOptions { overwrite: true, ..options(out, size) };
    pack(&[src.to_path_buf()], out, &opts, &())
}

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    (dir, src)
}

fn holds(archive: &Path, password: Option<&Password>, src: &Path) {
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("dest");
    let opened = Archive::open_with(archive, password, &()).unwrap();
    let report = extract(&opened, &dest, &ExtractOptions::default(), &()).unwrap();
    assert_eq!(report.skipped, []);
    let found = if dest.join("src").is_dir() { dest.join("src") } else { dest };
    assert_eq!(compare_trees(src, &found), Ok(()), "{}", archive.display());
}

#[test]
fn every_type_can_be_split_and_opened_from_any_part() {
    let (dir, src) = setup();
    for ending in ["zipit", "zip", "7z", "tar", "tar.gz"] {
        for key in [None, Some(Password::new("secret".into()))] {
            if key.is_some() && ending.starts_with("tar") {
                continue;
            }
            let name = format!("a {}.{ending}", key.is_some());
            let out = dir.path().join(&name);
            let opts = PackOptions { password: key.clone(), ..options(&out, 100_000) };
            let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
            let part = |n: u32| dir.path().join(format!("{name}.{n:03}"));
            assert_eq!((report.path, report.parts), (part(1), 4), "{name}");
            let sizes = (1..=4).map(|n| fs::metadata(part(n)).unwrap().len());
            let sizes: Vec<_> = sizes.collect();
            assert!(sizes[..3] == [100_000; 3] && (1..=100_000).contains(&sizes[3]), "{sizes:?}");
            assert_eq!(report.packed_bytes, sizes.iter().sum::<u64>());
            assert!(!out.exists() && !part(5).exists());
            for n in 1..=4 {
                holds(&part(n), key.as_ref(), &src);
            }
            if ending != "zipit" {
                let test = Command::new("7z").args(["t", "-psecret"]).arg(part(1)).output();
                let test = test.unwrap();
                let text = String::from_utf8_lossy(&test.stdout).into_owned();
                assert!(test.status.success(), "{name}: {text}");
            }
        }
    }
    let left = listing(dir.path()).into_iter().filter(|name| name.contains("zipit-"));
    assert_eq!(left.count(), 0);
}

#[test]
fn parts_of_any_size() {
    let (dir, src) = setup();
    let whole = dir.path().join("whole.zip");
    let len = pack_split(&src, &whole, u64::MAX).unwrap().packed_bytes;
    assert_eq!(listing(dir.path()), ["src", "whole.zip"], "one part is an ordinary file");
    let at = |name: &str| dir.path().join(name);
    // One byte more than the archive, exactly as much, one less, and 1 KB.
    for (size, parts) in [(len + 1, 1), (len, 1), (len - 1, 2), (1024, len.div_ceil(1024))] {
        let out = at(&format!("{size}.zip"));
        let report = pack_split(&src, &out, size).unwrap();
        assert_eq!(report.parts as u64, parts, "{size}");
        assert_eq!(report.path == out, parts == 1);
        holds(&report.path, None, &src);
    }
    // Ends with the end of a part.
    let report = pack_split(&src, &at("half.tar"), 512).unwrap();
    assert_eq!(fs::metadata(at(&format!("half.tar.{:03}", report.parts))).unwrap().len(), 512);
    assert!(report.parts < 1000);
}

/// The names get longer then.
#[test]
fn more_than_999_parts() {
    let (dir, src) = setup();
    let out = dir.path().join("a.tar");
    let report = pack_split(&src, &out, 300).unwrap();
    assert!(report.parts > 1000, "{}", report.parts);
    for n in ["001", "999", "1000", &report.parts.to_string()] {
        holds(&dir.path().join(format!("a.tar.{n}")), None, &src);
    }
    let result = pack_split(&src, &dir.path().join("b.tar"), 10);
    assert!(matches!(result, Err(Error::TooManyParts)), "{result:?}");
    assert!(!listing(dir.path()).iter().any(|name| name.starts_with('b')));
}

#[test]
fn existing_parts_are_not_replaced_without_asking() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    for existing in ["a.7z", "a.7z.001"] {
        let existing = dir.path().join(existing);
        fs::write(&existing, "old").unwrap();
        let result = pack_split(&src, &out, 100_000);
        assert!(matches!(&result, Err(Error::OutputExists(p)) if *p == existing), "{result:?}");
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        fs::remove_file(existing).unwrap();
    }
    // These don't belong to it.
    for other in ["a.7z.01", "a.7z.txt", "aa.7z.001", "a.7z.000"] {
        fs::write(dir.path().join(other), "other").unwrap();
    }
    pack_split(&src, &out, 100_000).unwrap();
    // A whole archive doesn't take the place of the parts, so nobody is asked.
    pack(std::slice::from_ref(&src), &out, &PackOptions { split: None, ..options(&out, 1) }, &())
        .unwrap();
    assert!(dir.path().join("a.7z.004").exists() && dir.path().join("a.7z.01").exists());
}

/// Backups may have a year at the end. Nothing without a first part is an old archive, and
/// beside such files, the new parts couldn't be opened.
#[test]
fn numbered_files_that_are_no_parts_are_never_replaced() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    pack_split(&src, &out, 100_000).unwrap();
    for other in ["a.7z.2024", "A.7Z.006"] {
        let other = dir.path().join(other);
        fs::write(&other, "mine").unwrap();
        let before = listing(dir.path());
        for result in [pack_split(&src, &out, 100_000), replace(&src, &out, 100_000)] {
            assert!(result.is_err());
            assert_eq!(listing(dir.path()), before);
            assert_eq!(fs::read(&other).unwrap(), b"mine");
        }
        fs::remove_file(other).unwrap();
    }
}

/// So that nobody says yes to less than what happens.
#[test]
fn the_question_names_all_old_parts() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    let parts = pack_split(&src, &out, 100_000).unwrap().parts;
    let all: Vec<_> = (1..=parts).map(|n| dir.path().join(format!("a.7z.{n:03}"))).collect();
    let result = pack_split(&src, &out, 100_000);
    assert!(matches!(&result, Err(Error::WouldOverwrite(files)) if *files == all), "{result:?}");
}

#[test]
fn replacing_leaves_only_the_new_parts() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    assert_eq!(pack_split(&src, &out, 50_000).unwrap().parts, 7);
    assert_eq!(replace(&src, &out, 200_000).unwrap().parts, 2);
    assert_eq!(listing(dir.path()), ["a.7z.001", "a.7z.002", "src"]);
    holds(&dir.path().join("a.7z.002"), None, &src);
    // Small enough for one file now, and then in parts again.
    assert_eq!(replace(&src, &out, 1 << 30).unwrap().parts, 1);
    assert_eq!(listing(dir.path()), ["a.7z", "src"]);
    assert_eq!(replace(&src, &out, 200_000).unwrap().parts, 2);
    assert_eq!(listing(dir.path()), ["a.7z.001", "a.7z.002", "src"]);
}

/// Some old parts may be needed by whoever has them open.
#[test]
fn if_an_old_part_is_in_use_all_of_them_stay() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    pack_split(&src, &out, 100_000).unwrap();
    let old: Vec<_> =
        (1..=4).map(|n| fs::read(dir.path().join(format!("a.7z.{n:03}"))).unwrap()).collect();
    let hold = File::options().read(true).share_mode(1).open(dir.path().join("a.7z.003")).unwrap();
    fs::write(src.join("new.txt"), "new").unwrap();
    let error = replace(&src, &out, 100_000).unwrap_err().to_string();
    assert!(error.contains("the archive is complete"), "{error}");
    drop(hold);
    for (n, old) in (1..).zip(old) {
        assert!(fs::read(dir.path().join(format!("a.7z.{n:03}"))).unwrap() == old, "part {n}");
    }
    // It may have taken hours, so it is kept, and can be opened as it is.
    holds(&dir.path().join("a.7z.zipit-part.001"), None, &src);
    // The next run replaces that.
    replace(&src, &out, 100_000).unwrap();
    assert_eq!(listing(dir.path()).len(), 5, "{:?}", listing(dir.path()));
}

/// The old one may hold the only copy of what can't be read now.
#[test]
fn an_incomplete_archive_replaces_no_old_parts() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    pack_split(&src, &out, 100_000).unwrap();
    let _hold = File::options().read(true).share_mode(0).open(src.join("a.txt")).unwrap();
    for number in [2, 3] {
        let report = replace(&src, &out, 100_000).unwrap();
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.path, dir.path().join(format!("a ({number}).7z.001")));
    }
    let archive = Archive::open(&dir.path().join("a.7z.001")).unwrap();
    assert_eq!(test_archive(&archive, &()).unwrap(), []);
}

/// Old parts in the folder aren't packed into the new ones, and no other file is lost.
#[test]
fn parts_inside_the_packed_folder() {
    let (dir, src) = setup();
    let out = src.join("a.7z");
    pack_split(&src, &out, 100_000).unwrap();
    fs::write(src.join("a.7z.zipit-part.002"), "left by a crash").unwrap();
    replace(&src, &out, 100_000).unwrap();
    let (extracted, first) = (dir.path().join("dest"), src.join("a.7z.001"));
    let archive = Archive::open(&first).unwrap();
    extract(&archive, &extracted, &ExtractOptions::default(), &()).unwrap();
    assert_eq!(listing(&extracted), ["a.txt", "sub"]);
    // Asked for by name, it would be deleted without being packed.
    let result = replace(&first, &out, 100_000);
    assert!(matches!(result, Err(Error::OutputIsInput(_))), "{result:?}");
    // This only looks like a part.
    drop(archive);
    for n in 1..=4 {
        fs::remove_file(src.join(format!("a.7z.{n:03}"))).unwrap();
    }
    fs::write(src.join("a.7z.001"), "my diary").unwrap();
    let result = replace(&src, &out, 100_000);
    assert!(matches!(result, Err(Error::OutputIsInput(_))), "{result:?}");
    assert_eq!(fs::read(src.join("a.7z.001")).unwrap(), b"my diary");
}

/// What a crashed run left must not get mixed up with the new parts.
#[test]
fn leftover_parts_are_removed() {
    let (dir, src) = setup();
    let out = dir.path().join("a.7z");
    for n in [1, 3, 9] {
        fs::write(dir.path().join(format!("a.7z.zipit-part.{n:03}")), "left").unwrap();
    }
    pack_split(&src, &out, 200_000).unwrap();
    assert_eq!(listing(dir.path()), ["a.7z.001", "a.7z.002", "src"]);
}

#[test]
fn a_missing_last_part_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    let password = Password::new("x".into());
    for password in [None, Some(password)] {
        let opts = PackOptions { split: Some(100_000), password, ..PackOptions::new(Mode::Fast) };
        let out = dir.path().join("a.zipit");
        let parts = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap().parts;
        assert!(parts > 2);
        for last in (2..=parts).rev() {
            let missing = dir.path().join(format!("a.zipit.{last:03}"));
            fs::remove_file(&missing).unwrap();
            let result = Archive::open(&dir.path().join("a.zipit.001"));
            let result = result.map(|archive| archive.kind());
            assert!(
                matches!(&result, Err(Error::MissingPart(path)) if *path == missing),
                "{result:?}"
            );
        }
        fs::remove_file(dir.path().join("a.zipit.001")).unwrap();
    }
}

//! Moving the packed files to the real recycle bin. These tests take their own files out of
//! it again.

mod common;

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use common::*;
use zipit_core::{
    Archive, ExtractOptions, Mode, Originals, PackKind, PackOptions, PackReport, extract, pack,
};
use zipit_testkit::compare_trees;

/// In the bin, `$I…` tells where `$R…` was. Returns and removes what came from this path.
fn take_from_bin(original: &Path) -> Vec<PathBuf> {
    let bin = original.ancestors().last().unwrap().join("$Recycle.Bin");
    // Windows doesn't let us see those of other users.
    let users = fs::read_dir(bin).unwrap().filter_map(|user| fs::read_dir(user.ok()?.path()).ok());
    let mut found = Vec::new();
    for info in users.flatten().map(|file| file.unwrap().path()) {
        let name = info.file_name().unwrap().to_str().unwrap().to_owned();
        let Some(rest) = name.strip_prefix("$I") else { continue };
        let Ok(bytes) = fs::read(&info) else { continue };
        let units: Vec<u16> = bytes
            .get(28..)
            .unwrap_or_default()
            .chunks(2)
            .map(|b| b[0] as u16 | (*b.get(1).unwrap_or(&0) as u16) << 8)
            .collect();
        let text = String::from_utf16_lossy(&units);
        if Path::new(text.trim_end_matches('\0')) == original {
            let content = info.with_file_name(format!("$R{rest}"));
            fs::remove_file(&info).unwrap();
            found.push(content);
        }
    }
    found
}

fn pack_and_recycle(inputs: &[PathBuf], out: &Path) -> PackReport {
    let kind = PackKind::from_name(out).unwrap();
    let opts = PackOptions { kind, recycle: true, ..PackOptions::new(Mode::Fast) };
    pack(inputs, out, &opts, &()).unwrap()
}

/// The recycle bin keeps short names as they are, so the long form is needed.
fn folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(dir.path()).unwrap();
    let real = real.to_str().unwrap().trim_start_matches(r"\\?\").into();
    (dir, real)
}

#[test]
fn the_originals_move_to_the_recycle_bin() {
    for ending in ["zipit", "zip", "7z", "tar", "tar.xz"] {
        let (_dir, dir) = folder();
        let (src, copy, out) =
            (dir.join("țest 🔑"), dir.join("copy"), dir.join(format!("a.{ending}")));
        tiny_tree(&src);
        tiny_tree(&copy);
        for name in ["a.txt", "sub/b.bin", "sub/c.txt", "sub/empty", "sub"] {
            let date = fs::metadata(src.join(name)).unwrap().modified().unwrap();
            zipit_testkit::set_modified(&copy.join(name), date);
        }
        let report = pack_and_recycle(std::slice::from_ref(&src), &out);
        assert_eq!(report.originals, Originals::Moved, "{ending}");
        assert!(!src.exists());
        // Really there, and not deleted.
        let found = take_from_bin(&src);
        assert_eq!(found.len(), 1);
        assert_eq!(compare_trees(&copy, &found[0]), Ok(()));
        fs::remove_dir_all(&found[0]).unwrap();
        let archive = Archive::open(&out).unwrap();
        extract(&archive, &dir.join("dest"), &ExtractOptions::default(), &()).unwrap();
        assert_eq!(compare_trees(&copy, &dir.join("dest")), Ok(()));
    }
}

#[test]
fn several_files_move_together() {
    let (_dir, dir) = folder();
    let files = ["one.txt", "read only.txt", "three.txt"].map(|name| dir.join(name));
    for file in &files {
        fs::write(file, "text").unwrap();
    }
    let mut locked = fs::metadata(&files[1]).unwrap().permissions();
    locked.set_readonly(true);
    fs::set_permissions(&files[1], locked).unwrap();
    let report = pack_and_recycle(&files, &dir.join("a.zip"));
    assert_eq!(report.originals, Originals::Moved);
    assert_eq!(listing(&dir), ["a.zip"]);
    for file in &files {
        let found = take_from_bin(file);
        assert_eq!(found.len(), 1);
        zipit_testkit::clear_readonly(&found[0]);
        fs::remove_file(&found[0]).unwrap();
    }
}

#[test]
fn if_something_was_left_out_all_stay() {
    let (_dir, dir) = folder();
    let src = dir.join("src");
    tiny_tree(&src);
    let hold = File::options().read(true).share_mode(0).open(src.join("a.txt")).unwrap();
    let report = pack_and_recycle(std::slice::from_ref(&src), &dir.join("a.zipit"));
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.originals, Originals::KeptBecause("a.txt couldn't be packed".into()));
    drop(hold);
    assert_eq!(listing(&src), ["a.txt", "sub"]);
    // Readable, but in use by a program: Windows can't move it.
    let hold = File::options().read(true).share_mode(1).open(src.join("a.txt")).unwrap();
    let report = pack_and_recycle(std::slice::from_ref(&src), &dir.join("b.zipit"));
    assert!(matches!(report.originals, Originals::KeptBecause(_)), "{:?}", report.originals);
    drop(hold);
    assert_eq!(listing(&src), ["a.txt", "sub"]);
    assert_eq!(listing(&src.join("sub")), ["b.bin", "c.txt", "empty"]);
    assert_eq!(take_from_bin(&src), Vec::<PathBuf>::new());
}

/// Windows moves one after the other, and stops at the one that is in use.
#[test]
fn if_one_of_several_is_in_use_all_stay() {
    let (_dir, dir) = folder();
    let files = ["one.txt", "two.txt", "three.txt"].map(|name| dir.join(name));
    for file in &files {
        fs::write(file, "text").unwrap();
    }
    let hold = File::options().read(true).share_mode(1).open(&files[1]).unwrap();
    let report = pack_and_recycle(&files, &dir.join("a.zip"));
    drop(hold);
    // Out of the real bin again first, if they did move.
    let moved: Vec<_> = files.iter().flat_map(|file| take_from_bin(file)).collect();
    moved.iter().for_each(|file| fs::remove_file(file).unwrap());
    assert_eq!(moved, Vec::<PathBuf>::new());
    let reason = "two.txt is open in another program";
    assert_eq!(report.originals, Originals::KeptBecause(reason.into()));
    assert_eq!(listing(&dir), ["a.zip", "one.txt", "three.txt", "two.txt"]);
}

#[test]
fn an_archive_in_the_folder_keeps_it() {
    let (_dir, dir) = folder();
    let src = dir.join("src");
    tiny_tree(&src);
    let report = pack_and_recycle(std::slice::from_ref(&src), &src.join("a.zipit"));
    let reason = "the new archive is in the same folder";
    assert_eq!(report.originals, Originals::KeptBecause(reason.into()));
    assert_eq!(listing(&src), ["a.txt", "a.zipit", "sub"]);
}

#[test]
fn nothing_is_moved_unless_asked() {
    let (_dir, dir) = folder();
    let src = dir.join("src");
    tiny_tree(&src);
    let opts = PackOptions::new(Mode::Fast);
    let report = pack(std::slice::from_ref(&src), &dir.join("a.zipit"), &opts, &()).unwrap();
    assert_eq!(report.originals, Originals::Kept);
    assert_eq!(listing(&src), ["a.txt", "sub"]);
}

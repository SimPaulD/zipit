mod common;

use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use common::*;
use zipit_core::format::{EntryKind, write_index};
use zipit_core::{Archive, Error, Existing, ExtractOptions, Mode, Progress, extract, test_archive};
use zipit_testkit::{clear_readonly, compare_trees, noise, sample_tree};

const MODES: [Mode; 3] = [Mode::Fast, Mode::Balanced, Mode::Max];

fn options(existing: Existing) -> ExtractOptions {
    ExtractOptions { existing, ..Default::default() }
}

/// Flips one byte in the block that holds `path`.
fn damage_block_of(archive: &Path, path: &str) {
    let index = index_of(archive);
    let entry = index.entries.iter().find(|e| e.path == path).unwrap();
    let EntryKind::File { runs, .. } = &entry.kind else { panic!("{path} is not a file") };
    let block = &index.blocks[index.chunks[runs[0].first as usize].block as usize];
    let file = OpenOptions::new().read(true).write(true).open(archive).unwrap();
    let mut byte = [0];
    file.seek_read(&mut byte, block.offset + 2).unwrap();
    file.seek_write(&[byte[0] ^ 1], block.offset + 2).unwrap();
}

#[test]
fn an_empty_folder_survives() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    fs::create_dir(&src).unwrap();
    pack_to(&src, &out, Mode::Fast);
    let dest = dir.path().join("dest");
    extract(&Archive::open(&out).unwrap(), &dest, &options(Existing::Stop), &()).unwrap();
    assert_eq!(compare_trees(&src, &dest), Ok(()));
}

#[test]
fn every_mode_restores_the_whole_tree() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    sample_tree(&src);
    std::thread::scope(|s| {
        for mode in MODES {
            let (src, dir) = (&src, dir.path());
            s.spawn(move || {
                let (out, dest) =
                    (dir.join(format!("{mode:?}.zipit")), dir.join(format!("{mode:?}")));
                pack_to(src, &out, mode);
                let archive = Archive::open(&out).unwrap();
                let report = extract(&archive, &dest, &options(Existing::Stop), &()).unwrap();
                assert!(report.skipped.is_empty(), "{:?}", report.skipped);
                assert_eq!(compare_trees(src, &dest), Ok(()), "{mode:?}");
                clear_readonly(&dest);
            });
        }
    });
    clear_readonly(&src);
}

#[test]
fn one_file_or_one_folder_can_be_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let archive = Archive::open(&out).unwrap();
    let several = |names: &[&str], dest: &str| {
        let only = names.iter().map(|name| name.to_string()).collect();
        let opts = ExtractOptions { only, ..options(Existing::Stop) };
        extract(&archive, &dir.path().join(dest), &opts, &())
    };
    let only = |name: &str, dest: &str| several(&[name], dest);
    only("sub/c.txt", "one").unwrap();
    assert_eq!(listing(&dir.path().join("one")), ["sub"]);
    assert_eq!(listing(&dir.path().join("one/sub")), ["c.txt"]);
    only("sub", "folder").unwrap();
    assert_eq!(listing(&dir.path().join("folder/sub")), ["b.bin", "c.txt", "empty"]);
    assert!(matches!(only("su", "none"), Err(Error::NoSuchEntry(n)) if n == "su"));
    assert!(
        matches!(several(&["sub", "/", "x", "y", "z"], "none"), Err(Error::NoSuchEntry(n)) if n == "/")
    );
    assert!(!dir.path().join("none").exists());
    // A name inside another one is no contradiction.
    several(&["sub", "sub/empty", "sub/b.bin", "sub/c.txt"], "both").unwrap();
    assert_eq!(listing(&dir.path().join("both/sub")), ["b.bin", "c.txt", "empty"]);
    let report = several(&[r"SUB\c.txt", "a.txt", "sub/c.txt", "sub/empty/"], "some").unwrap();
    assert_eq!(report.files, 2);
    assert_eq!(listing(&dir.path().join("some")), ["a.txt", "sub"]);
    assert_eq!(listing(&dir.path().join("some/sub")), ["c.txt", "empty"]);
}

/// Every name was once compared with every file.
#[test]
fn many_names_are_found_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..5000 {
        fs::write(src.join(format!("a file with a longer name {i}")), "").unwrap();
    }
    let out = dir.path().join("a.zipit");
    pack_to(&src, &out, Mode::Fast);
    let archive = Archive::open(&out).unwrap();
    let only = archive.entries().iter().skip(1).map(|entry| entry.path.clone()).collect();
    let opts = ExtractOptions { only, existing: Existing::Skip, ..Default::default() };
    let dest = dir.path().join("dest");
    let report = extract(&archive, &dest, &opts, &()).unwrap();
    assert_eq!(report.files, 4999);
    let start = std::time::Instant::now();
    assert_eq!(extract(&archive, &dest, &opts, &()).unwrap().kept_existing, 4999);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn conflicts_stop_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("A.TXT"), "mine").unwrap();
    let result = extract(&Archive::open(&out).unwrap(), &dest, &options(Existing::Stop), &());
    assert!(matches!(result, Err(Error::WouldOverwrite(p)) if p == [dest.join("a.txt")]));
    assert_eq!(listing(&dest), ["A.TXT"]);
    assert_eq!(fs::read(dest.join("A.TXT")).unwrap(), b"mine");
}

#[test]
fn skip_keeps_existing_files_and_overwrite_replaces_them() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let archive = Archive::open(&out).unwrap();
    fs::create_dir(&dest).unwrap();
    let mine = dest.join("a.txt");
    fs::write(&mine, "mine").unwrap();
    let mut readonly = fs::metadata(&mine).unwrap().permissions();
    readonly.set_readonly(true);
    fs::set_permissions(&mine, readonly).unwrap();

    let report = extract(&archive, &dest, &options(Existing::Skip), &()).unwrap();
    assert_eq!((report.kept_existing, report.files), (1, 2));
    assert!(report.skipped.is_empty());
    assert_eq!(fs::read(&mine).unwrap(), b"mine");

    let report = extract(&archive, &dest, &options(Existing::Overwrite), &()).unwrap();
    assert_eq!((report.kept_existing, report.files), (0, 3));
    assert_eq!(compare_trees(&src, &dest), Ok(()));
}

#[test]
fn failed_overwrite_keeps_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    damage_block_of(&out, "sub/b.bin");
    fs::create_dir_all(dest.join("sub")).unwrap();
    fs::write(dest.join("sub/b.bin"), "old but good").unwrap();
    let report =
        extract(&Archive::open(&out).unwrap(), &dest, &options(Existing::Overwrite), &()).unwrap();
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].path, Path::new("sub/b.bin"));
    assert_eq!(fs::read(dest.join("sub/b.bin")).unwrap(), b"old but good");
    assert_eq!(listing(&dest.join("sub")), ["b.bin", "c.txt", "empty"]);
}

#[test]
fn a_file_in_use_is_listed_and_the_rest_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("a.txt"), "mine").unwrap();
    let in_use = OpenOptions::new().read(true).share_mode(0).open(dest.join("a.txt")).unwrap();
    let report =
        extract(&Archive::open(&out).unwrap(), &dest, &options(Existing::Overwrite), &()).unwrap();
    drop(in_use);
    assert_eq!((report.files, report.skipped.len()), (2, 1));
    assert_eq!(listing(&dest), ["a.txt", "sub"]);
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"mine");
}

#[test]
fn a_damaged_block_only_affects_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    damage_block_of(&out, "sub/b.bin");
    let archive = Archive::open(&out).unwrap();
    let named: Vec<_> = test_archive(&archive, &()).unwrap().into_iter().map(|s| s.path).collect();
    assert_eq!(named, [Path::new("sub/b.bin")]);
    let report = extract(&archive, &dest, &options(Existing::Stop), &()).unwrap();
    assert_eq!((report.files, report.skipped.len()), (2, 1));
    fs::remove_file(src.join("sub/b.bin")).unwrap();
    let date = fs::metadata(dest.join("sub")).unwrap().modified().unwrap();
    zipit_testkit::set_modified(&src.join("sub"), date);
    assert_eq!(compare_trees(&src, &dest), Ok(()));
}

#[test]
fn a_block_from_a_newer_version_only_affects_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let mut index = index_of(&out);
    index.blocks[0].filters = vec![200, 1, 2, 3]; // holds a.txt and sub/c.txt
    let bytes = fs::read(&out).unwrap();
    let last = index.blocks.last().unwrap();
    let end = last.offset + u64::from(last.packed_len);
    let mut changed = bytes[..end as usize].to_vec();
    write_index(&mut changed, &index, end).unwrap();
    fs::write(&out, changed).unwrap();

    let archive = Archive::open(&out).unwrap();
    let report = extract(&archive, &dest, &options(Existing::Stop), &()).unwrap();
    assert_eq!(report.files, 1);
    assert_eq!(report.skipped.len(), 2);
    for item in &report.skipped {
        assert!(item.reason.contains("newer version"), "{}", item.reason);
    }
    assert_eq!(fs::read(dest.join("sub/b.bin")).unwrap(), fs::read(src.join("sub/b.bin")).unwrap());
    assert_eq!(test_archive(&archive, &()).unwrap().len(), 2);
}

#[test]
fn a_good_archive_passes_the_test() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Balanced);
    assert!(test_archive(&Archive::open(&out).unwrap(), &()).unwrap().is_empty());
}

#[test]
fn cancelling_a_new_folder_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out, dest) =
        (dir.path().join("src"), dir.path().join("a.zipit"), dir.path().join("dest"));
    tiny_tree(&src);
    fs::write(src.join("big"), noise("big", 30_000_000)).unwrap();
    pack_to(&src, &out, Mode::Fast);
    let opts = ExtractOptions { threads: 1, ..options(Existing::Stop) };
    let result = extract(&Archive::open(&out).unwrap(), &dest, &opts, &CancelSoon::default());
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(listing(dir.path()), ["a.zipit", "src"]);
}

/// Like a USB stick that is pulled out.
#[test]
fn a_destination_that_disappears_ends_the_work() {
    struct PullOut(PathBuf);
    impl Progress for PullOut {
        fn update(&self, _: u64, _: u64, _: u64) {
            // Files that are being written stay a moment longer.
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    fs::create_dir(&src).unwrap();
    for i in 0..60 {
        fs::write(src.join(format!("{i}.jpg")), noise(&i.to_string(), 500_000)).unwrap();
    }
    pack_to(&src, &out, Mode::Fast);
    let archive = Archive::open(&out).unwrap();
    let (new, existing) = (dir.path().join("new"), dir.path().join("existing"));
    fs::create_dir(&existing).unwrap();
    for (dest, root) in [(&new, dir.path().join("new.zipit-part")), (&existing, existing.clone())] {
        let result = extract(&archive, dest, &options(Existing::Stop), &PullOut(root));
        assert!(matches!(&result, Err(Error::Gone(path)) if path == dest), "{result:?}");
    }
}

#[test]
fn downloaded_mark_is_passed_on() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_to(&src, &out, Mode::Fast);
    let mark = "[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(dir.path().join("a.zipit:Zone.Identifier"), mark).unwrap();
    let dest = dir.path().join("dest");
    extract(&Archive::open(&out).unwrap(), &dest, &options(Existing::Stop), &()).unwrap();
    assert_eq!(fs::read_to_string(dest.join("a.txt:Zone.Identifier")).unwrap(), mark);
}

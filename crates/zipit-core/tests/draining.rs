//! Extracting an archive that is freed on the way. Needs `7z` (NanaZip or 7-Zip).

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use zipit_core::drain::testing::steps_of;
use zipit_core::{Archive, CantDrain, Error, Mode, PackKind, PackOptions, pack, plan_drain};
use zipit_testkit::{noise, write_small_tree};

fn options() -> PackOptions {
    PackOptions { threads: 4, memory_limit: 1 << 30, ..PackOptions::new(Mode::Fast) }
}

/// Packs a folder with `small_tree`, some larger files and equal ones as this type.
fn sample(dir: &Path, name: &str, key: Option<&str>, split: Option<u64>) -> PathBuf {
    let tree = dir.join("tree");
    if !tree.exists() {
        write_small_tree(&tree);
        fs::create_dir(tree.join("more")).unwrap();
        for n in 0..12 {
            fs::write(tree.join(format!("more/{n}.bin")), noise(&format!("{n}"), 700_000)).unwrap();
        }
        let same = [noise("same", 900_000), noise("3", 700_000)].concat();
        fs::write(tree.join("more/a.bin"), &same).unwrap();
        fs::write(tree.join("more/z.bin"), &same).unwrap();
    }
    let out = dir.join(name);
    let kind = PackKind::from_name(&out).unwrap();
    let opts = PackOptions { kind, password: key.map(password), split, ..options() };
    pack(&[tree], &out, &opts, &()).unwrap().path
}

fn open(path: &Path, key: Option<&str>) -> Archive {
    Archive::open_with(path, key.map(password).as_ref(), &()).unwrap()
}

const PART: u64 = 3_000_000;

#[test]
fn every_type_lists_its_steps() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("a.zipit", None, None),
        ("b.zipit", Some("pass"), None),
        ("c.zipit", None, Some(PART)),
        ("a.zip", None, None),
        ("b.zip", Some("pass"), None),
        ("c.zip", None, Some(PART)),
        ("a.7z", None, None),
        ("b.7z", Some("pass"), None),
        ("a.tar", None, None),
    ];
    for (name, key, split) in cases {
        let path = sample(dir.path(), name, key, split);
        let archive = open(&path, key);
        let steps = steps_of(&archive).unwrap().unwrap();
        assert!(steps.len() > 1, "{name}");
        if !name.ends_with("zipit") {
            let files: BTreeSet<_> = steps.iter().flat_map(|(files, ..)| files.clone()).collect();
            let all = archive.entries().iter().enumerate();
            let all = all.filter(|(_, entry)| entry.file_size().is_some_and(|size| size > 0));
            assert!(all.into_iter().all(|(i, _)| files.contains(&i)), "{name}");
        }
        // Everything that can be freed is gone, and the list can still be read.
        let parts: Vec<_> = if split.is_some() {
            let numbered = |n| path.with_extension(format!("{n:03}"));
            (1..).map(numbered).take_while(|part| part.exists()).collect()
        } else {
            vec![path.clone()]
        };
        let mut bytes = parts.iter().flat_map(|part| fs::read(part).unwrap()).collect::<Vec<_>>();
        let (len, mut freed) = (bytes.len() as u64, 0);
        for range in steps.iter().flat_map(|(_, _, frees)| frees.clone()) {
            assert!(range.start < range.end && range.end <= len, "{name}: {range:?} of {len}");
            freed += range.end - range.start;
            bytes[range.start as usize..range.end as usize].fill(0);
        }
        assert!(freed > len * 9 / 10, "{name}: {freed} of {len}");
        let copy = dir.path().join("copy").join(name);
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, &bytes).unwrap();
        // The password of a .zip can only be checked with a file that is still there.
        let key = key.filter(|_| !name.ends_with("zip"));
        assert_eq!(open(&copy, key).entries(), archive.entries(), "{name}");
        let plan = plan_drain(&archive, &dir.path().join("new"), false).unwrap();
        // All in one round.
        let (size, spare) = (archive.total_size(), plan.needed - (256 << 20));
        assert!(spare >= size && spare < size + 300_000, "{name}: {spare} for {size}");
        assert!(plan.free > 1 << 30);
    }
}

#[test]
fn links_in_a_zip_can_still_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.zip");
    let script = "import sys, zipfile
z = zipfile.ZipFile(sys.argv[1], 'w')
z.writestr('a.bin', b'x' * 200000)
link = zipfile.ZipInfo('link'); link.create_system = 3; link.external_attr = 0o120777 << 16
z.writestr(link, 'a.bin')
z.writestr('b.bin', b'y' * 200000)
z.close()";
    let (ok, text) = run("python", &["-I", "-c", script], &[&path]);
    assert!(ok, "{text}");
    let archive = open(&path, None);
    let mut bytes = fs::read(&path).unwrap();
    for range in steps_of(&archive).unwrap().unwrap().into_iter().flat_map(|step| step.2) {
        bytes[range.start as usize..range.end as usize].fill(0);
    }
    fs::write(&path, bytes).unwrap();
    assert_eq!(open(&path, None).entries(), archive.entries());
}

fn why_not(path: &Path) -> CantDrain {
    match plan_drain(&open(path, None), &path.with_file_name("new"), false) {
        Err(Error::CantDrain(why)) => why,
        other => panic!("{}: {other:?}", path.display()),
    }
}

#[test]
fn types_that_cant() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.tar.gz", "a.tar.xz", "a.tar.zst", "a.tar.bz2"] {
        assert_eq!(why_not(&sample(dir.path(), name, None, None)), CantDrain::Stream, "{name}");
    }
    let single = dir.path().join("b.txt.gz");
    fs::write(&single, gz(b"hello")).unwrap();
    assert_eq!(why_not(&single), CantDrain::Stream);
    for name in ["rar/rar.rar", "cab/mszip.cab", "wim/nanazip.wim"] {
        let from = Path::new("tests/fixtures").join(name);
        assert_eq!(why_not(&from), CantDrain::Kind, "{name}");
    }

    let zip = sample(dir.path(), "a.zip", None, None);
    plan_drain(&open(&zip, None), &dir.path().join("new"), false).unwrap();
    let mut permissions = fs::metadata(&zip).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&zip, permissions.clone()).unwrap();
    assert_eq!(why_not(&zip), CantDrain::ReadOnly);
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&zip, permissions).unwrap();
    let second = dir.path().join("second.zip");
    fs::hard_link(&zip, &second).unwrap();
    assert_eq!(why_not(&zip), CantDrain::OtherNames);
    fs::remove_file(second).unwrap();

    let mut tar = Tar::default();
    tar.file("a.txt", b"hello").file("CON", b"not on Windows");
    let path = dir.path().join("name.tar");
    fs::write(&path, tar.end()).unwrap();
    assert!(matches!(why_not(&path), CantDrain::LeftOut(item) if item.path == Path::new("CON")));
    let mut tar = Tar::default();
    tar.file("a.txt", b"hello").add("pipe", b'6', "", b"");
    fs::write(&path, tar.end()).unwrap();
    assert!(matches!(why_not(&path), CantDrain::LeftOut(item) if item.path == Path::new("pipe")));
}

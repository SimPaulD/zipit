//! Archives with a program in front. Which program doesn't matter here, so it is this one.

mod common;

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use common::*;
use zipit_core::format::looks_like_archive;
use zipit_core::{
    Archive, CantChange, Error, ExtractOptions, Kind, Mode, Originals, PackKind, PackOptions,
    Password, cant_change, extract, pack, test_archive,
};
use zipit_testkit::{check_small_tree, compare_trees, write_small_tree};

fn options() -> PackOptions {
    PackOptions { exe: std::env::current_exe().ok(), ..PackOptions::new(Mode::Fast) }
}

fn extracted(archive: &Path, password: Option<&Password>, dest: &Path) {
    let archive = Archive::open_with(archive, password, &()).unwrap();
    assert_eq!(archive.kind(), Kind::Zipit);
    assert_eq!(test_archive(&archive, &()).unwrap(), []);
    extract(&archive, dest, &ExtractOptions::default(), &()).unwrap();
}

#[test]
fn a_program_and_an_archive_in_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a ä.v2.exe"));
    tiny_tree(&src);
    let password = Password::new("pä55".into());
    for password in [None, Some(password)] {
        let opts = PackOptions { password: password.clone(), overwrite: true, ..options() };
        let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        assert_eq!((report.path, report.beside), (out.clone(), None));
        assert_eq!(report.packed_bytes, fs::metadata(&out).unwrap().len());
        let program = fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(fs::read(&out).unwrap().starts_with(&program));
        assert!(looks_like_archive(&out));
        assert_eq!(listing(dir.path()), ["a ä.v2.exe", "src"]);
        let dest = tempfile::tempdir().unwrap();
        extracted(&out, password.as_ref(), dest.path());
        assert_eq!(compare_trees(&src, dest.path()), Ok(()));
    }
    // Any other program isn't an archive.
    let program = std::env::current_exe().unwrap();
    assert!(!looks_like_archive(&program));
    assert!(matches!(Archive::open(&program), Err(Error::NotAnArchive)));
}

/// A signature is behind the program, and isn't valid any more with an archive there.
#[test]
fn a_signature_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let (src, plain, signed) =
        (dir.path().join("src"), dir.path().join("plain.exe"), dir.path().join("signed.exe"));
    tiny_tree(&src);
    pack(std::slice::from_ref(&src), &plain, &options(), &()).unwrap();
    let mut program = fs::read(std::env::current_exe().unwrap()).unwrap();
    let header = u32::from_le_bytes(program[0x3c..0x40].try_into().unwrap()) as usize;
    let entry = header + 24 + 112 + 4 * 8;
    let len = program.len() as u32;
    program[entry..entry + 4].copy_from_slice(&len.to_le_bytes());
    program[entry + 4..entry + 8].copy_from_slice(&500u32.to_le_bytes());
    program.extend([1; 500]);
    let starter = dir.path().join("starter.exe");
    fs::write(&starter, program).unwrap();
    let opts = PackOptions { exe: Some(starter), ..options() };
    pack(&[src], &signed, &opts, &()).unwrap();
    assert!(fs::read(plain).unwrap() == fs::read(signed).unwrap());
}

#[test]
fn a_cut_one_is_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.exe"));
    tiny_tree(&src);
    pack(&[src], &out, &options(), &()).unwrap();
    let whole = fs::read(&out).unwrap();
    let program = fs::metadata(std::env::current_exe().unwrap()).unwrap().len() as usize;
    for len in [whole.len() - 1, whole.len() - 40, program + 20] {
        fs::write(&out, &whole[..len]).unwrap();
        assert!(matches!(Archive::open(&out), Err(Error::Damaged(_))), "{len}");
    }
}

/// Then the program only looks for the archive beside it.
#[test]
fn parts_stay_beside_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.exe"));
    tiny_tree(&src);
    let opts = PackOptions { split: Some(200), ..options() };
    let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
    assert!(report.parts > 1);
    assert_eq!(report.path, out);
    assert_eq!(report.beside, Some(dir.path().join("a.zipit.001")));
    extracted(&dir.path().join("a.zipit.001"), None, &dir.path().join("dest"));
    assert_eq!(compare_trees(&src, &dir.path().join("dest")), Ok(()));
    let files = listing(dir.path());
    // Either of them may exist already.
    for taken in ["a.exe", "a.zipit.001"] {
        for file in &files {
            if file.starts_with("a.") && file != taken {
                fs::remove_file(dir.path().join(file)).ok();
            }
        }
        let before = fs::read(dir.path().join(taken)).unwrap();
        let result = pack(std::slice::from_ref(&src), &out, &opts, &());
        let is_taken = |path: &PathBuf| path.ends_with(taken);
        assert!(matches!(&result, Err(Error::OutputExists(path)) if is_taken(path)), "{result:?}");
        assert_eq!(fs::read(dir.path().join(taken)).unwrap(), before);
        let opts = PackOptions { overwrite: true, ..opts.clone() };
        pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        assert_eq!(listing(dir.path()), files);
    }
}

/// An archive with that name has nothing to do with it, and may be one of the files.
#[test]
fn an_archive_with_the_same_name_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    fs::write(src.join("a.zipit"), "mine").unwrap();
    let out = src.join("a.exe");
    let opts = PackOptions { recycle: true, ..options() };
    let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
    assert!(matches!(report.originals, Originals::KeptBecause(_)));
    assert_eq!(listing(&src), ["a.exe", "a.txt", "a.zipit", "sub"]);
    let archive = Archive::open(&out).unwrap();
    let names: Vec<_> = archive.entries().iter().map(|entry| &*entry.path).collect();
    assert!(names.contains(&"a.zipit") && !names.contains(&"a.exe"), "{names:?}");
}

#[test]
fn only_a_zipit_can_be_behind_a_program() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    let wrong_type = PackOptions { kind: PackKind::Zip, ..options() };
    let no_program = PackOptions { exe: Some(src.join("a.txt")), ..options() };
    for (opts, name) in [(wrong_type, "a.exe"), (options(), "a.zipit"), (no_program, "a.exe")] {
        let result = pack(std::slice::from_ref(&src), &dir.path().join(name), &opts, &());
        assert!(result.is_err());
        assert_eq!(listing(dir.path()), ["src"]);
    }
}

/// Both get a new name, or the program wouldn't find its archive.
#[test]
fn an_incomplete_one_replaces_neither_file() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.exe"));
    tiny_tree(&src);
    let opts = PackOptions { split: Some(1 << 20), overwrite: true, ..options() };
    pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
    let old = [&out, &dir.path().join("a.zipit")].map(|path| fs::read(path).unwrap());
    fs::write(dir.path().join("a (2).zipit"), "mine").unwrap();
    let _in_use = File::options().write(true).share_mode(0).open(src.join("a.txt")).unwrap();
    let report = pack(&[src], &out, &opts, &()).unwrap();
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.path, dir.path().join("a (3).exe"));
    assert_eq!(report.beside, Some(dir.path().join("a (3).zipit")));
    assert!(old == [&out, &dir.path().join("a.zipit")].map(|path| fs::read(path).unwrap()));
    assert_eq!(
        listing(dir.path()),
        ["a (2).zipit", "a (3).exe", "a (3).zipit", "a.exe", "a.zipit", "src"]
    );
}

/// A program with something behind it.
fn with_program(data: &[u8]) -> Vec<u8> {
    let mut program = fs::read(std::env::current_exe().unwrap()).unwrap();
    program.extend(data);
    program
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

fn check_other(name: &str, bytes: &[u8], kind: Kind) {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join("setup.exe"), dir.path().join("out"));
    fs::write(&path, bytes).unwrap();
    assert!(looks_like_archive(&path), "{name}");
    let archive = Archive::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(archive.kind(), kind, "{name}");
    assert_eq!(cant_change(&archive), Some(CantChange::Program), "{name}");
    assert_eq!(test_archive(&archive, &()).unwrap(), [], "{name}");
    let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
    assert_eq!(report.skipped, [], "{name}");
    check_small_tree(&dest, std::time::Duration::from_secs(2))
        .unwrap_or_else(|e| panic!("{name}: {e}"));
}

/// A `.zip` whose list counts the program too, as `zip -A` makes it.
fn adjusted(mut zip: Vec<u8>, by: usize) -> Vec<u8> {
    let number = |zip: &[u8], at: usize| u32::from_le_bytes(zip[at..at + 4].try_into().unwrap());
    let end = zip.windows(4).rposition(|mark| mark == b"PK\x05\x06").unwrap();
    let mut at = number(&zip, end + 16) as usize;
    let add = |zip: &mut [u8], at: usize| {
        let sum = number(zip, at) + by as u32;
        zip[at..at + 4].copy_from_slice(&sum.to_le_bytes());
    };
    add(&mut zip, end + 16);
    while zip[at..].starts_with(b"PK\x01\x02") {
        add(&mut zip, at + 42);
        let lens =
            [28, 30, 32].map(|i| usize::from(u16::from_le_bytes([zip[at + i], zip[at + i + 1]])));
        at += 46 + lens.iter().sum::<usize>();
    }
    zip
}

#[test]
fn self_extracting_archives_of_other_programs() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, out) = (dir.path().join("tree"), dir.path().join("nana.exe"));
    write_small_tree(&tree);
    let inside = format!("{}\\*", tree.display());
    let (is_good, text) = run("7z", &["a", "-sfx", "-bso0"], &[&out, Path::new(&inside)]);
    assert!(is_good, "{text}");
    check_other("made by NanaZip", &fs::read(&out).unwrap(), Kind::SevenZip);

    let (seven, zip) = (fixture("7z/nanazip-lzma2.7z"), fixture("zip/nanazip-deflate.zip"));
    let program_len = with_program(b"").len();
    for (name, data, kind) in [
        ("7z", seven.clone(), Kind::SevenZip),
        ("zip", zip.clone(), Kind::Zip),
        ("adjusted zip", adjusted(zip.clone(), program_len), Kind::Zip),
    ] {
        check_other(name, &with_program(&data), kind);
        // Installers have their settings in between, and a signature at the end.
        let between = 3_000_000;
        let data = match name {
            "adjusted zip" => adjusted(zip.clone(), program_len + between),
            _ => data,
        };
        let data = [vec![b';'; between], data, vec![1; 5000]].concat();
        check_other(&format!("{name} with more around it"), &with_program(&data), kind);
    }

    // The library for this type opens the parts itself.
    let path = dir.path().join("rar.exe");
    for name in ["rar/rar5_win32.rar", "rar/rar_windows.rar"] {
        fs::write(&path, with_program(&fixture(name))).unwrap();
        let archive = Archive::open(&path).unwrap();
        assert_eq!((archive.kind(), cant_change(&archive)), (Kind::Rar, Some(CantChange::Rar)));
        assert_eq!(test_archive(&archive, &()).unwrap(), []);
        assert!(!archive.entries().is_empty());
    }
}

#[test]
fn a_rar_in_parts_with_a_program() {
    let dir = tempfile::tempdir().unwrap();
    let part = |i: u32| format!("rar5_multiarchive_solid.part{i:02}");
    let first = dir.path().join(part(1) + ".exe");
    fs::write(&first, with_program(&fixture(&format!("rar/{}.rar", part(1))))).unwrap();
    for i in 2..=4 {
        fs::write(dir.path().join(part(i) + ".rar"), fixture(&format!("rar/{}.rar", part(i))))
            .unwrap();
    }
    let archive = Archive::open(&first).unwrap();
    assert_eq!(test_archive(&archive, &()).unwrap(), []);
    let missing = dir.path().join(part(3) + ".rar");
    fs::remove_file(&missing).unwrap();
    let result = Archive::open(&first).err();
    assert!(matches!(&result, Some(Error::MissingPart(path)) if *path == missing), "{result:?}");
}

#[test]
fn ordinary_programs_are_no_archives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.exe");
    let is_archive = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        let result = Archive::open(&path);
        assert_eq!(result.is_ok(), looks_like_archive(&path));
        if let Err(e) = &result {
            assert!(matches!(e, Error::NotAnArchive), "{e}");
        }
        result.is_ok()
    };
    assert!(!is_archive(&fs::read(r"C:\Windows\System32\notepad.exe").unwrap()));
    assert!(!is_archive(&with_program(b"")));
    // The marks alone mean nothing.
    let rar = fixture("rar/rar5_win32.rar");
    for mark in
        [&b"7z\xbc\xaf\x27\x1c"[..], b"Rar!\x1a\x07\0", &rar[..8], b"PK\x03\x04", b"PK\x05\x06"]
    {
        assert!(!is_archive(&with_program(&[mark, &[7; 100]].concat())), "{mark:?}");
    }
    // Inside of the program, such as in one that makes archives.
    let mut program = with_program(b"");
    let seven = fixture("7z/nanazip-lzma2.7z");
    let at = program.len() - seven.len() - 1000;
    program[at..at + seven.len()].copy_from_slice(&seven);
    assert!(!is_archive(&program));
    // Too far behind it.
    let far = [vec![0; (4 << 20) + 1], seven].concat();
    assert!(!is_archive(&with_program(&far)));
    // An archive in an archive that isn't compressed: the outer one counts.
    let stored = dir.path().join("inner");
    fs::write(&stored, fixture("7z/nanazip-lzma2.7z")).unwrap();
    let outer = dir.path().join("outer.zip");
    let (is_good, text) = run("7z", &["a", "-mx0", "-bso0"], &[&outer, &stored]);
    assert!(is_good, "{text}");
    assert!(is_archive(&with_program(&fs::read(&outer).unwrap())));
    let archive = Archive::open(&path).unwrap();
    assert_eq!((archive.kind(), archive.entries().len()), (Kind::Zip, 1));
}

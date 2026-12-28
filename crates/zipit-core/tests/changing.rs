//! Adding, deleting and renaming in archives that are there already. Needs `7z` (NanaZip or
//! 7-Zip), Python and Windows' own `tar`.

mod common;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use common::*;
use rayon::prelude::*;
use zipit_core::format::{EntryKind, read_index};
use zipit_core::scan::{self, ScanItem};
use zipit_core::{
    Archive, CantChange, Changes, Error, ExtractOptions, Mode, PackKind, PackOptions, PackReport,
    Progress, Result, cant_change, change, check_changes, extract, pack,
};
use zipit_testkit::{SMALL_TREE_DATE, hex_noise, noise};

const TYPES: [&str; 8] = ["zip", "7z", "zipit", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"];

fn options() -> PackOptions {
    PackOptions { threads: 4, memory_limit: 1 << 30, ..PackOptions::new(Mode::Fast) }
}

fn pack_as(inputs: &[PathBuf], out: &Path, key: Option<&str>) {
    let kind = PackKind::from_name(out).unwrap();
    let opts = PackOptions { kind, password: key.map(password), ..options() };
    pack(inputs, out, &opts, &()).unwrap();
}

fn open(path: &Path, key: Option<&str>) -> Archive {
    Archive::open_with(path, key.map(password).as_ref(), &()).unwrap()
}

fn change_it(path: &Path, key: Option<&str>, changes: &Changes) -> Result<PackReport> {
    change(&open(path, key), changes, &options(), &())
}

fn names(path: &Path, key: Option<&str>) -> Vec<String> {
    let mut names: Vec<_> =
        open(path, key).entries().iter().map(|entry| entry.path.clone()).collect();
    names.sort();
    names
}

fn text(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn delete(names: &[&str]) -> Changes {
    Changes { delete: text(names), ..Default::default() }
}

fn rename(from: &str, to: &str) -> Changes {
    Changes { rename: vec![(from.into(), to.into())], ..Default::default() }
}

fn add(path: &Path, folder: &str) -> Changes {
    Changes { add: vec![(path.into(), folder.into())], ..Default::default() }
}

fn python(script: &str, paths: &[&Path]) -> String {
    let (ok, text) = run("python", &["-I", "-X", "utf8", "-c", script], paths);
    assert!(ok, "{text}");
    text
}

/// Small files and ones that are packed in several pieces.
fn write_tree(root: &Path) {
    for (name, data) in [
        ("keep.txt", b"keep me".to_vec()),
        ("private.txt", b"delete me".to_vec()),
        ("large.txt", hex_noise("large", 3_000_000)),
        ("Folder/ä.txt", b"umlaut".to_vec()),
        ("Folder/noise.bin", noise("noise", 1_500_000)),
        ("Folder/old/1.txt", b"one".to_vec()),
        ("Folder/old/deep/2.bin", noise("two", 200_000)),
        ("Folder/empty.txt", Vec::new()),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fs::create_dir(root.join("nothing here")).unwrap();
}

/// Moving files changes the dates of folders.
fn same_folder_dates(root: &Path) {
    for entry in walkdir::WalkDir::new(root).into_iter().map(|entry| entry.unwrap()) {
        if entry.file_type().is_dir() {
            zipit_testkit::set_modified(entry.path(), UNIX_EPOCH + SMALL_TREE_DATE);
        }
    }
}

#[test]
fn everything_at_once() {
    TYPES.par_iter().for_each(|ending| {
        for key in [None, Some("pä55 ț🔑")] {
            if key.is_some() && ending.contains("tar") {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let (src, new) = (dir.path().join("src"), dir.path().join("new"));
            let out = dir.path().join(format!("a.{ending}"));
            write_tree(&src);
            same_folder_dates(&src);
            pack_as(std::slice::from_ref(&src), &out, key);
            fs::create_dir_all(new.join("Photos/2024")).unwrap();
            fs::write(new.join("Photos/2024/1.jpg"), noise("photo", 1_200_000)).unwrap();
            fs::write(new.join("Photos/list.txt"), "a list").unwrap();
            fs::write(new.join("keep.txt"), "a newer one").unwrap();
            same_folder_dates(&new);
            let changes = Changes {
                delete: text(&["private.txt", "folder/OLD"]),
                rename: vec![
                    ("Folder".into(), "Ördner".into()),
                    ("large.txt".into(), "LARGE.txt".into()),
                ],
                add: vec![
                    (new.join("Photos"), "ördner".into()),
                    (new.join("Photos/list.txt"), String::new()),
                    (new.join("keep.txt"), String::new()),
                ],
                replace: true,
                ..Default::default()
            };
            let report = change_it(&out, key, &changes).unwrap();
            assert_eq!(listing(dir.path()), [&format!("a.{ending}"), "new", "src"]);
            assert_eq!((report.path.as_path(), report.files), (out.as_path(), 8), "{ending}");
            assert_eq!(report.packed_bytes, fs::metadata(&out).unwrap().len());
            assert_eq!((report.added, report.skipped), (4, vec![]));

            fs::remove_file(src.join("private.txt")).unwrap();
            fs::remove_dir_all(src.join("Folder/old")).unwrap();
            fs::rename(src.join("Folder"), src.join("Ördner")).unwrap();
            fs::rename(src.join("large.txt"), src.join("LARGE.txt")).unwrap();
            fs::copy(new.join("Photos/list.txt"), src.join("list.txt")).unwrap();
            fs::copy(new.join("keep.txt"), src.join("keep.txt")).unwrap();
            fs::rename(new.join("Photos"), src.join("Ördner/Photos")).unwrap();
            same_folder_dates(&src);
            assert_eq!(report.raw_bytes, open(&out, key).total_size());
            everybody_reads(&out, key, &src);
        }
    });
}

/// Only what the new archive has to hold is compressed again.
#[test]
fn a_zip_keeps_everything_about_its_files() {
    const MAKE: &str = r#"
import sys, zipfile, struct
class Pipe:
    "Can't go back, so the sizes follow the data."
    def __init__(self, path): self.file = open(path, "wb")
    def write(self, data): return self.file.write(data)
    def flush(self): self.file.flush()
def item(name, mode, method=zipfile.ZIP_DEFLATED):
    item = zipfile.ZipInfo(name, (1999, 12, 31, 23, 59, 58))
    item.create_system, item.external_attr, item.compress_type = 3, mode << 16, method
    item.comment = ("about " + name).encode()
    item.extra = struct.pack("<HHBII", 0x7875, 9, 1, 1000, 1000) + b"\xfe\xca\x04\x00mine"
    return item
with zipfile.ZipFile(sys.argv[1] if len(sys.argv) < 3 else Pipe(sys.argv[1]), "w") as z:
    z.comment = "for äll".encode("cp437")
    z.writestr(item("run.sh", 0o100755), b"echo hello\n" * 1000)
    z.writestr(item("bz.txt", 0o100600, zipfile.ZIP_BZIP2), b"bz" * 1000)
    z.writestr(item("stored", 0o100644, zipfile.ZIP_STORED), b"stored")
    z.writestr(item("folder/", 0o040750, zipfile.ZIP_STORED), b"")
    z.writestr(item("folder/link", 0o120777, zipfile.ZIP_STORED), b"../run.sh")
    z.writestr(item("gone.txt", 0o100644), b"private")
"#;
    const SHOW: &str = r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    print("comment", z.comment)
    assert z.testzip() is None
    for i in z.infolist():
        z.fp.seek(i.header_offset)
        head = z.fp.read(30)
        n, e = int.from_bytes(head[26:28], "little"), int.from_bytes(head[28:30], "little")
        name, extra, data = z.fp.read(n), z.fp.read(e), z.fp.read(i.compress_size)
        print(i.filename, name, i.date_time, i.create_system, oct(i.external_attr), i.comment,
              i.extra, extra, i.compress_type, i.CRC, data[:99], len(data), "|",
              i.flag_bits, head[4:14])
"#;
    let show = |path: &Path| python(SHOW, &[path]);
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("new.txt");
    fs::write(&new, "new").unwrap();
    for stream in [false, true] {
        let path = dir.path().join("a.zip");
        let mark = Path::new("stream");
        python(MAKE, &[path.as_path(), mark][..if stream { 2 } else { 1 }]);
        let before = show(&path);
        assert!(before.contains("b'about run.sh'"), "{before}");
        change_it(&path, None, &Changes { delete: text(&["gone.txt"]), ..add(&new, "") }).unwrap();
        let after = show(&path);
        let want: Vec<_> = before.lines().filter(|line| !line.starts_with("gone")).collect();
        let kept: Vec<_> = after.lines().filter(|line| !line.starts_with("new")).collect();
        assert_eq!(kept, want);
        assert!(nanazip("t", &path, "").0);

        change_it(&path, None, &rename("run.sh", "läuft.sh")).unwrap();
        change_it(&path, None, &rename("folder", "Ordner")).unwrap();
        let renamed = show(&path);
        for (old, new) in [("run.sh", "läuft.sh"), ("folder/link", "Ordner/link")] {
            // Everything after the date, but not the flag that tells how the name is stored.
            let line = |text: &str, name: &str| {
                let line = text.lines().find(|line| line.starts_with(&format!("{name} ")));
                line.unwrap().split(" (1999").nth(1).unwrap().split(" | ").next().unwrap().into()
            };
            let (old, new): (String, String) = (line(&before, old), line(&renamed, new));
            assert_eq!(new, old);
        }
        assert!(renamed.contains(r"comment b'for \x84ll'"), "{renamed}");
        let (ok, list) = nanazip("t", &path, "");
        assert!(ok, "{list}");
        fs::remove_file(&path).unwrap();
    }
}

/// Such a name has no mark that says how its letters are stored.
#[test]
fn names_from_old_programs_stay_readable() {
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("new.txt");
    fs::write(&new, "new").unwrap();
    let (zip, tar) = (dir.path().join("a.zip"), dir.path().join("a.tar"));
    let mut old = Zip::default();
    old.add(&ZipFile { name: b"\x84/\x81.txt", data: b"1", ..Default::default() });
    old.add(&ZipFile { name: b"x\\y.txt", data: b"2", ..Default::default() });
    fs::write(&zip, old.end(0)).unwrap();
    let mut old = Tar::default().end();
    old.clear();
    for name in [&b"\x84/\x81.txt"[..], b"x/y.txt"] {
        let mut one = Tar::default();
        one.file(&"n".repeat(name.len()), b"1");
        one.0[..name.len()].copy_from_slice(name);
        one.0[148..156].fill(b' ');
        let sum: u32 = one.0[..512].iter().map(|&byte| u32::from(byte)).sum();
        one.0[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        old.extend(one.0);
    }
    old.extend([0; 1024]);
    fs::write(&tar, old).unwrap();
    for path in [zip, tar] {
        change_it(&path, None, &add(&new, "x")).unwrap();
        assert_eq!(names(&path, None), ["x/new.txt", "x/y.txt", "ä/ü.txt"]);
        assert!(!fs::read(&path).unwrap().windows(2).any(|two| two == "ü".as_bytes()));
        change_it(&path, None, &rename("ä", "ö")).unwrap();
        assert_eq!(names(&path, None), ["x/new.txt", "x/y.txt", "ö/ü.txt"]);
        let (ok, list) = nanazip("l", &path, "");
        assert!(ok && list.contains(r"ö\ü.txt"), "{list}");
    }
}

#[test]
fn a_tar_keeps_everything_about_its_files() {
    const MAKE: &str = r#"
import io, sys, tarfile
long = "a folder with a long name/" * 5 + "ünï.txt"
with tarfile.open(sys.argv[1], "w", format=int(sys.argv[2])) as t:
    def add(name, data=b"", **more):
        i = tarfile.TarInfo(name)
        i.size, i.mtime, i.mode, i.uid, i.gid = len(data), 1234567890, 0o640, 1234, 5678
        i.uname, i.gname = "somebody", "group"
        for key, value in more.items(): setattr(i, key, value)
        t.addfile(i, io.BytesIO(data))
    add(".", type=tarfile.DIRTYPE)
    add("run.sh", b"run" * 1000, mode=0o755)
    add("gone", b"private" * 1000)
    add(long, b"long")
    add("sub", type=tarfile.DIRTYPE, mode=0o700)
    add("sub/link", type=tarfile.SYMTYPE, linkname="../run.sh")
    add("sub/run too", type=tarfile.LNKTYPE, linkname="run.sh")
    add("sub/run three", type=tarfile.LNKTYPE, linkname="run.sh")
"#;
    const SHOW: &str = r#"
import sys, tarfile
with tarfile.open(sys.argv[1]) as t:
    for i in t:
        data = t.extractfile(i).read() if i.isfile() else b""
        print(i.name, i.type, i.linkname or "-", oct(i.mode), i.uid, i.gid, i.uname, i.gname,
              i.mtime, i.size, data[:20], sep="|")
"#;
    let show =
        |path: &Path| -> Vec<String> { python(SHOW, &[path]).lines().map(str::to_owned).collect() };
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("new.txt");
    fs::write(&new, "new").unwrap();
    // The formats of POSIX (ustar can't hold such names), GNU and PAX.
    for (format, compressed) in [("1", false), ("2", false), ("1", true), ("2", true)] {
        let path = dir.path().join("a.tar");
        let make = || {
            python(MAKE, &[&path, Path::new(format)]);
            if compressed {
                fs::write(&path, gz(&fs::read(&path).unwrap())).unwrap();
            }
        };
        make();
        let before = show(&path);
        change_it(&path, None, &Changes { delete: text(&["gone"]), ..add(&new, "sub") }).unwrap();
        let after = show(&path);
        let want: Vec<_> = before.iter().filter(|line| !line.starts_with("gone")).collect();
        assert_eq!(after[..after.len() - 1].iter().collect::<Vec<_>>(), want);
        assert!(after.last().unwrap().starts_with("sub/new.txt|"), "{after:?}");

        // Hard links name their original.
        let long = "ein sehr langer Name mit ü ".repeat(5) + "x";
        change_it(&path, None, &rename("run.sh", &long)).unwrap();
        change_it(&path, None, &rename("sub", "Ünter")).unwrap();
        let after = show(&path);
        let line = |start: &str| after.iter().find(|line| line.starts_with(start)).unwrap();
        assert!(line(&format!("{long}|")).ends_with(
            "|b'0'|-|0o755|1234|5678|somebody|group|1234567890|3000|b'runrunrunrunrunrunru'"
        ));
        assert!(
            line("Ünter/run too|").starts_with(&format!("Ünter/run too|b'1'|{long}|0o640|1234"))
        );
        assert!(line("Ünter/link|").contains("|../run.sh|"));
        assert!(line("Ünter|").contains("|b'5'|-|0o700|"));
        assert!(nanazip("t", &path, "").0);

        // And one of them becomes the original if that is deleted.
        make();
        change_it(&path, None, &delete(&["run.sh"])).unwrap();
        let after = show(&path);
        let line = |start: &str| after.iter().find(|line| line.starts_with(start)).unwrap();
        assert!(line("sub/run too|").starts_with("sub/run too|b'0'|-|0o755|1234|"), "{after:?}");
        assert!(line("sub/run three|").contains("|b'1'|sub/run too|"), "{after:?}");
        assert_eq!(open(&path, None).total_size(), 7000 + 6000 + 4);
    }
}

/// `tar -r` adds a file again to replace it.
#[test]
fn an_older_version_in_a_tar_goes_with_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.tar");
    let mut tar = Tar::default();
    tar.file("a", b"first secret").add("b", b'1', "a", b"").file("a", b"second").file("c", b"c");
    fs::write(&path, tar.end()).unwrap();
    change_it(&path, None, &delete(&["c"])).unwrap();
    let dest = dir.path().join("out");
    zipit_extract(&path, None, &dest);
    assert_eq!(fs::read(dest.join("a")).unwrap(), b"second");
    assert_eq!(fs::read(dest.join("b")).unwrap(), b"first secret");
    change_it(&path, None, &delete(&["b"])).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(!bytes.windows(6).any(|bytes| bytes == b"secret"));
    assert!(bytes.windows(6).any(|bytes| bytes == b"second"));
}

#[test]
fn a_password_stays_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let (src, new) = (dir.path().join("a.txt"), dir.path().join("new.txt"));
    fs::write(&src, "old").unwrap();
    fs::write(&new, "new and private").unwrap();
    let path = dir.path().join("a.zip");
    // Old programs had other ways to turn letters into bytes.
    for (method, key) in [("AES256", "secret"), ("ZipCrypto", "secret"), ("old", "grün")] {
        if method == "old" {
            let bytes = zipit_core::winfs::to_old_encodings(key).remove(0);
            assert_ne!(bytes, key.as_bytes());
            let options = zip::write::SimpleFileOptions::default()
                .with_aes_encryption_bytes(zip::AesMode::Aes256, &bytes);
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            zip.start_file("a.txt", options).unwrap();
            zip.write_all(b"old").unwrap();
            zip.finish().unwrap();
        } else {
            let method = format!("-mem={method}");
            let args = ["a", "-tzip", &method, &format!("-p{key}")];
            assert!(run("7z", &args, &[&path, &src]).0);
        }
        let locked = Archive::open(&path).unwrap();
        let result = change(&locked, &add(&new, ""), &options(), &());
        assert!(matches!(result, Err(Error::PasswordNeeded)), "{result:?}");
        // Whatever the options say.
        let opts = PackOptions { password: Some(password("other")), ..options() };
        change(&open(&path, Some(key)), &add(&new, ""), &opts, &()).unwrap();
        let (_, list) = run("7z", &["l", "-slt"], &[&path]);
        assert_eq!(list.matches("Encrypted = +").count(), 2, "{list}");
        assert!(!key.is_ascii() || nanazip("t", &path, key).0, "{method} {key}");
        zipit_extract(&path, Some(key), &dir.path().join("out"));
        fs::remove_dir_all(dir.path().join("out")).unwrap();
        fs::remove_file(&path).unwrap();
    }
}

/// Made on Linux, where these are different files.
#[test]
fn names_that_differ_only_in_case() {
    let script = r#"
import io, sys, tarfile, zipfile
names = ['src/Makefile', 'src/makefile', 'src/x', 'B', 'b']
with zipfile.ZipFile(sys.argv[1], 'w') as z:
    for name in names: z.writestr(name, name)
with tarfile.open(sys.argv[2], 'w') as t:
    for name in names:
        info = tarfile.TarInfo(name); info.size = len(name)
        t.addfile(info, io.BytesIO(name.encode()))
"#;
    let dir = tempfile::tempdir().unwrap();
    let (zip, tar) = (dir.path().join("a.zip"), dir.path().join("a.tar"));
    python(script, &[&zip, &tar]);
    let added = dir.path().join("makefile");
    fs::write(&added, "new").unwrap();
    for path in [&zip, &tar] {
        change_it(path, None, &delete(&["b"])).unwrap();
        assert_eq!(names(path, None), ["B", "src/Makefile", "src/makefile", "src/x"]);
        change_it(path, None, &delete(&["B"])).unwrap();
        change_it(path, None, &Changes { replace: true, ..add(&added, "src") }).unwrap();
        assert_eq!(names(path, None), ["src/Makefile", "src/makefile", "src/x"]);
        let error = change_it(path, None, &rename("src/x", "src/MAKEFILE")).unwrap_err();
        assert!(matches!(error, Error::BadName(_)), "{error}");
        change_it(path, None, &rename("src/Makefile", "src/old")).unwrap();
        assert_eq!(names(path, None), ["src/makefile", "src/old", "src/x"]);
        change_it(path, None, &delete(&["src/makefile"])).unwrap();
        let out = dir.path().join(format!("{} out", path.extension().unwrap().display()));
        extract(&open(path, None), &out, &ExtractOptions::default(), &()).unwrap();
        assert_eq!(fs::read(out.join("src/old")).unwrap(), b"src/Makefile");
        assert_eq!(names(path, None), ["src/old", "src/x"]);
    }
}

#[test]
fn nothing_may_be_left() {
    for ending in TYPES {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        tiny_tree(&src);
        pack_as(std::slice::from_ref(&src), &path, None);
        change_it(&path, None, &delete(&["a.txt", "sub"])).unwrap();
        assert_eq!(names(&path, None), [""; 0], "{ending}");
        assert!(ending == "zipit" || nanazip("t", &path, "").0, "{ending}");
        change_it(&path, None, &add(&src.join("a.txt"), "again")).unwrap();
        assert_eq!(names(&path, None), ["again/a.txt"], "{ending}");
    }
}

/// Nor in a place that no program shows.
#[test]
fn what_is_deleted_is_gone() {
    const PIECE: usize = 32;
    TYPES.par_iter().for_each(|ending| {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        fs::create_dir(&src).unwrap();
        for name in ["1", "2", "3", "4"] {
            fs::write(src.join(name), noise(name, 200_000)).unwrap();
        }
        pack_as(std::slice::from_ref(&src), &path, None);
        let secret = noise("2", 200_000);
        // Any 64 bytes in a row hold one of these.
        let pieces: HashSet<&[u8]> = secret.as_chunks::<PIECE>().0.iter().map(|p| &p[..]).collect();
        let is_there = || {
            let bytes = fs::read(&path).unwrap();
            bytes.windows(PIECE).any(|piece| pieces.contains(piece))
        };
        assert!(is_there() || ending.contains("tar."), "{ending}");
        change_it(&path, None, &delete(&["2"])).unwrap();
        assert!(!is_there(), "{ending}");
        fs::remove_file(src.join("2")).unwrap();
        same_folder_dates(&src);
        everybody_reads(&path, None, &src);
    });
}

#[test]
fn hidden_names_stay_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("a.7z"));
    write_tree(&src);
    let new = dir.path().join("brandnew.txt");
    fs::write(&new, "new").unwrap();
    let wide = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
    // Also with nothing in it that could be encrypted itself.
    let empty = src.join("Folder/empty.txt");
    for (hidden, input) in [("on", &src), ("on", &empty), ("off", &src)] {
        let header = format!("-mhe={hidden}");
        assert!(run("7z", &["a", "-psecret", &header], &[&path, input]).0);
        for changes in [add(&new, "Added"), delete(&["Added"]), add(&new, "again")] {
            change_it(&path, Some("secret"), &changes).unwrap();
            let bytes = fs::read(&path).unwrap();
            for name in ["brandnew", "Folder", "empty", "again"] {
                assert!(!bytes.windows(2 * name.len()).any(|part| part == wide(name)), "{name}");
            }
            match (hidden, Archive::open(&path)) {
                ("on", Err(Error::PasswordNeeded)) => {}
                ("off", Ok(archive)) => assert!(archive.locked()),
                (_, result) => panic!("{hidden}: {:?}", result.err()),
            }
            assert!(nanazip("t", &path, "secret").0);
            assert!(!nanazip("t", &path, "wrong").0);
        }
        let everything: Vec<_> = names(&path, Some("secret"));
        let top = everything.iter().map(|name| name.split('/').next().unwrap());
        change_it(&path, Some("secret"), &delete(&top.collect::<Vec<_>>())).unwrap();
        assert_eq!(names(&path, (hidden == "on").then_some("secret")), [""; 0]);
        assert_eq!(Archive::open(&path).is_err(), hidden == "on");
        fs::remove_file(&path).unwrap();
    }
}

/// The compressed data of each block.
fn blocks(path: &Path) -> HashSet<Vec<u8>> {
    let bytes = fs::read(path).unwrap();
    let mut file = File::open(path).unwrap();
    let places: Vec<(u64, u64)> = if path.extension().unwrap() == "7z" {
        let archive = sevenz_rust2::Archive::read(&mut file, &"".into()).unwrap();
        let starts = archive.stream_map.pack_stream_offsets().iter();
        let starts = starts.map(|start| 32 + archive.pack_pos() + start);
        starts.zip(archive.pack_sizes().iter().copied()).collect()
    } else {
        let index = read_index(&mut file).unwrap();
        index.blocks.iter().map(|block| (block.offset, block.packed_len.into())).collect()
    };
    places.into_iter().map(|(at, len)| bytes[at as usize..][..len as usize].to_vec()).collect()
}

#[test]
fn other_blocks_are_only_copied() {
    for ending in ["7z", "zipit"] {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        fs::create_dir(&src).unwrap();
        for number in 0..60 {
            let data = hex_noise(&number.to_string(), 400_000);
            fs::write(src.join(format!("{number}.txt")), data).unwrap();
        }
        pack_as(std::slice::from_ref(&src), &path, None);
        let before = blocks(&path);
        assert!(before.len() >= 2, "{ending}: {}", before.len());
        // Another mode would compress them differently.
        let opts = PackOptions { mode: Mode::Balanced, ..options() };
        change(&open(&path, None), &delete(&["50.txt"]), &opts, &()).unwrap();
        let after = blocks(&path);
        assert_eq!(before.difference(&after).count(), 1, "{ending}");
        assert_eq!(after.difference(&before).count(), 1, "{ending}");
        fs::remove_file(src.join("50.txt")).unwrap();
        same_folder_dates(&src);
        everybody_reads(&path, None, &src);
    }
}

#[test]
fn a_zipit_still_stores_everything_once() {
    for key in [None, Some("secret")] {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join("a.zipit"));
        fs::create_dir(&src).unwrap();
        let data = noise("same", 3_000_000);
        for (name, data) in [("1", &data[..]), ("2", &data), ("3", b"another")] {
            fs::write(src.join(name), data).unwrap();
        }
        pack_as(std::slice::from_ref(&src), &path, key);
        let size = || fs::metadata(&path).unwrap().len();
        let before = size();
        change_it(&path, key, &delete(&["1"])).unwrap();
        // The list is compressed, and with other dates that takes a few bytes more or less.
        assert!(size() < before + 100, "{} {before}", size());
        change_it(&path, key, &add(&src.join("1"), "copy")).unwrap();
        assert!(size() < before + 1000, "{} {before}", size());
        let dest = dir.path().join("out");
        zipit_extract(&path, key, &dest);
        assert!(fs::read(dest.join("2")).unwrap() == data);
        assert!(fs::read(dest.join("copy/1")).unwrap() == data);
        change_it(&path, key, &delete(&["2", "copy"])).unwrap();
        assert!(size() < 1000, "{}", size());
    }
}

/// With the same one, the encryption of a new archive would give away what differs.
#[test]
fn a_changed_zipit_has_a_new_key() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("a.zipit"));
    tiny_tree(&src);
    pack_as(std::slice::from_ref(&src), &path, Some("secret"));
    let salt = || fs::read(&path).unwrap()[16..32].to_vec();
    let before = salt();
    change_it(&path, Some("secret"), &rename("a.txt", "b.txt")).unwrap();
    assert_ne!(salt(), before);
    assert!(matches!(Archive::open(&path), Err(Error::PasswordNeeded)));
}

/// Some 7z files have a single block that is much larger than the memory should be.
#[test]
fn a_7z_with_everything_in_one_block() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("a.7z"));
    write_tree(&src);
    // Zipit's own blocks have 16 MB in this mode.
    fs::write(src.join("huge.txt"), hex_noise("huge", 17_000_000)).unwrap();
    fs::write(src.join("sound.bin"), noise("sound", 9_000_000)).unwrap();
    fs::write(src.join("sound 2.bin"), noise("sound 2", 9_000_000)).unwrap();
    same_folder_dates(&src);
    for (method, key) in [("LZMA2", Some("secret")), ("PPMd", None)] {
        let method = format!("-m0={method}");
        let mut args = vec!["a", "-ms=on", "-mqs=off", "-mx=1", &method];
        args.extend(key.map(|_| "-psecret"));
        assert!(run("7z", &args, &[&path, &src.join("*")]).0);
        change_it(&path, key, &delete(&["private.txt", "Folder/old/1.txt"])).unwrap();
        let expected = dir.path().join("expected");
        let copy = |from: &Path| {
            let to = expected.join(from.strip_prefix(&src).unwrap());
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(from, to).unwrap();
        };
        for file in walkdir::WalkDir::new(&src).into_iter().map(|file| file.unwrap()) {
            match file.file_name().to_str().unwrap() {
                "private.txt" | "1.txt" => {}
                "nothing here" => fs::create_dir_all(expected.join("nothing here")).unwrap(),
                _ if file.file_type().is_file() => copy(file.path()),
                _ => {}
            }
        }
        same_folder_dates(&expected);
        everybody_reads(&path, key, &expected);
        let archive = sevenz_rust2::Archive::open_with_password(&path, &key.unwrap_or("").into());
        let sizes = archive.unwrap().blocks.into_iter().map(|block| block.get_unpack_size());
        // Only the huge file.
        assert_eq!(sizes.filter(|&size| size > 16 << 20).count(), 1);
        fs::remove_dir_all(expected).unwrap();
        fs::remove_file(&path).unwrap();
    }
}

/// Runs this, and expects that nothing has happened to the archive or beside it.
fn fails(path: &Path, attempt: impl FnOnce() -> Result<PackReport>) -> Error {
    let folder = path.parent().unwrap();
    let before = (fs::read(path).unwrap(), listing(folder));
    let error = attempt().unwrap_err();
    assert!((fs::read(path).unwrap(), listing(folder)) == before, "{error}");
    error
}

#[test]
fn a_change_that_fails_changes_nothing() {
    TYPES.par_iter().for_each(|ending| {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        write_tree(&src);
        pack_as(std::slice::from_ref(&src), &path, None);
        let new = dir.path().join("new.bin");
        fs::write(&new, noise("new", 1_500_000)).unwrap();
        let archive = open(&path, None);

        let error =
            fails(&path, || change(&archive, &add(&new, ""), &options(), &CancelSoon::default()));
        assert!(matches!(error, Error::Cancelled), "{ending}: {error}");
        for small in [false, true] {
            if small {
                fs::write(&new, "small").unwrap();
            }
            let _hold = File::options().read(true).share_mode(0).open(&new).unwrap();
            let error = fails(&path, || change(&archive, &add(&new, ""), &options(), &()));
            assert!(matches!(&error, Error::Io { path, .. } if *path == new), "{ending}: {error}");
        }
        for (changes, want) in [
            (delete(&["a.txt", "missing"]), "a.txt"),
            (rename("missing", "b"), "missing"),
            (rename("keep.txt", "large.txt"), "large.txt"),
            (rename("keep.txt", "a:b"), "a:b"),
            (add(&new, "../up"), "../up"),
            (add(&dir.path().join("not there"), ""), "not there"),
        ] {
            let error = fails(&path, || change(&archive, &changes, &options(), &()));
            assert!(error.to_string().contains(want), "{ending}: {error}");
        }
        let error = fails(&path, || change(&archive, &add(&path, ""), &options(), &()));
        assert!(matches!(error, Error::OutputIsInput(_)), "{ending}: {error}");
        let old = src.join("keep.txt");
        let error = fails(&path, || change(&archive, &add(&old, ""), &options(), &()));
        assert!(
            matches!(&error, Error::WouldOverwrite(files) if *files == [Path::new("keep.txt")])
        );

        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let error = fails(&path, || change(&archive, &delete(&["keep.txt"]), &options(), &()));
        assert!(error.to_string().contains("read-only"), "{ending}: {error}");
        zipit_testkit::clear_readonly(dir.path());
    });
}

#[test]
fn a_damaged_file_is_not_carried_on() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("a.zip"));
    write_tree(&src);
    pack_as(std::slice::from_ref(&src), &path, None);
    let mut bytes = fs::read(&path).unwrap();
    let at = bytes.windows(9).position(|name| name == b"noise.bin").unwrap() + 5000;
    bytes[at] ^= 1;
    fs::write(&path, bytes).unwrap();
    let error = fails(&path, || change_it(&path, None, &delete(&["keep.txt"])));
    assert!(matches!(&error, Error::Damaged(why) if why.contains("noise.bin")), "{error}");
    // Deleting it helps.
    change_it(&path, None, &delete(&["Folder/noise.bin"])).unwrap();
}

/// Whatever is wrong with an archive, a change works or leaves it alone.
#[test]
fn random_damage_costs_no_archive() {
    TYPES.par_iter().for_each(|ending| {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        let new = dir.path().join("new.txt");
        fs::write(&new, "new").unwrap();
        tiny_tree(&src);
        fs::write(src.join("sub/b.bin"), noise("b", 700)).unwrap();
        pack_as(std::slice::from_ref(&src), &path, None);
        let good = fs::read(&path).unwrap();
        let changes = Changes { rename: vec![("sub".into(), "süb".into())], ..add(&new, "") };
        for round in 0..150 {
            let random = noise(&format!("{ending} {round}"), 9);
            let at = u32::from_le_bytes(*random.first_chunk().unwrap()) as usize % good.len();
            let mut bad = good.clone();
            match random[8] % 3 {
                0 => bad[at] ^= random[4].max(1),
                1 => bad[at] = 0xff,
                _ => bad.truncate(at),
            }
            fs::write(&path, &bad).unwrap();
            let Ok(archive) = Archive::open(&path) else { continue };
            match change(&archive, &changes, &options(), &()) {
                Ok(_) => assert!(names(&path, None).contains(&"new.txt".to_owned())),
                Err(_) => assert!(fs::read(&path).unwrap() == bad, "{ending} {round}"),
            }
            assert_eq!(listing(dir.path()).len(), 3, "{ending} {round}");
        }
    });
}

/// Does something when the archive is written, long after it was opened.
struct Meanwhile<F: Fn() + Sync>(std::sync::Once, F);

impl<F: Fn() + Sync> Progress for Meanwhile<F> {
    fn checking(&self, _: u64, _: u64) {
        self.0.call_once(&self.1);
    }
}

#[test]
fn an_archive_that_another_program_has_changed_stays() {
    for ending in TYPES {
        let dir = tempfile::tempdir().unwrap();
        let (src, path) = (dir.path().join("src"), dir.path().join(format!("a.{ending}")));
        let (new, copy) = (dir.path().join("new"), dir.path().join("copy"));
        tiny_tree(&src);
        pack_as(std::slice::from_ref(&src), &path, None);
        fs::copy(&path, &copy).unwrap();
        fs::write(&new, "new").unwrap();
        let replace = || {
            fs::copy(&copy, dir.path().join("other")).unwrap();
            fs::rename(dir.path().join("other"), &path).unwrap();
        };
        let write = || {
            std::thread::sleep(Duration::from_millis(20));
            let mut file = File::options().append(true).open(&path).unwrap();
            file.write_all(&[0; 512]).unwrap();
        };
        for meanwhile in [&replace as &(dyn Fn() + Sync), &write] {
            // Before anything was done, and at the last moment.
            let archive = open(&path, None);
            meanwhile();
            let error = fails(&path, || change(&archive, &add(&new, ""), &options(), &()));
            assert!(matches!(error, Error::ChangedMeanwhile(_)), "{ending}: {error}");
            if ending != "zip" {
                continue;
            }
            fs::copy(&copy, &path).unwrap();
            let archive = open(&path, None);
            let progress = Meanwhile(std::sync::Once::new(), meanwhile);
            let result = change(&archive, &add(&new, ""), &options(), &progress);
            assert!(matches!(result, Err(Error::ChangedMeanwhile(_))), "{result:?}");
            assert!(fs::read(&path).unwrap().starts_with(&fs::read(&copy).unwrap()));
            assert_eq!(listing(dir.path()), ["a.zip", "copy", "new", "src"]);
        }
        fs::copy(&copy, &path).unwrap();
        let archive = open(&path, None);
        drop(fs::rename(&path, dir.path().join("moved")));
        let result = change(&archive, &add(&new, ""), &options(), &());
        assert!(matches!(result, Err(Error::ChangedMeanwhile(_))), "{ending}: {result:?}");
    }
}

#[test]
fn a_downloaded_archive_stays_marked() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("a.zip"));
    tiny_tree(&src);
    pack_as(std::slice::from_ref(&src), &path, None);
    let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    zipit_core::winfs::write_web_mark(&path, mark).unwrap();
    change_it(&path, None, &delete(&["a.txt"])).unwrap();
    assert_eq!(zipit_core::winfs::read_web_mark(&path).unwrap(), mark);
}

/// It would grow each time.
#[test]
fn a_folder_with_the_archive_in_it_can_be_added() {
    let dir = tempfile::tempdir().unwrap();
    let (src, path) = (dir.path().join("src"), dir.path().join("src/a.zip"));
    tiny_tree(&src);
    pack_as(&[src.join("a.txt")], &path, None);
    change_it(&path, None, &add(&src, "")).unwrap();
    let want =
        ["a.txt", "src", "src/a.txt", "src/sub", "src/sub/b.bin", "src/sub/c.txt", "src/sub/empty"];
    assert_eq!(names(&path, None), want);
}

#[test]
fn what_cannot_be_changed_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.txt");
    fs::write(&src, noise("a", 5000)).unwrap();
    let inputs = std::slice::from_ref(&src);
    let fixture =
        |name: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    let rar = fs::read_dir(fixture("rar")).unwrap().map(|file| file.unwrap().path());
    let rar = rar.filter(|path| Archive::open(path).is_ok_and(|a| !a.locked())).min().unwrap();
    let single = dir.path().join("a.txt.gz");
    pack_as(inputs, &single, None);
    let split = dir.path().join("s.zip");
    let opts = PackOptions { kind: PackKind::Zip, split: Some(2000), ..options() };
    let split = pack(inputs, &split, &opts, &()).unwrap().path;
    let program = dir.path().join("p.exe");
    let opts = PackOptions { exe: std::env::current_exe().ok(), ..options() };
    pack(inputs, &program, &opts, &()).unwrap();
    let (pipe, cut) = (dir.path().join("pipe.tar"), dir.path().join("cut.tar"));
    let mut tar = Tar::default();
    fs::write(&pipe, tar.file("a", b"a").add("pipe", b'6', "", b"").end()).unwrap();
    fs::write(&cut, &Tar::default().file("a", &[1; 5000]).0[..3000]).unwrap();
    for (path, want) in [
        (&rar, CantChange::Rar),
        (&single, CantChange::SingleFile),
        (&split, CantChange::Split),
        (&program, CantChange::Program),
        (&pipe, CantChange::HoldsUnknown),
        (&cut, CantChange::HoldsUnknown),
    ] {
        let archive = open(path, None);
        assert_eq!(cant_change(&archive), Some(want), "{}", path.display());
        let result = change(&archive, &add(&src, "x"), &options(), &());
        assert!(matches!(result, Err(Error::CantChange(why)) if why == want), "{result:?}");
    }
    for ending in TYPES {
        let path = dir.path().join(format!("a.{ending}"));
        pack_as(inputs, &path, None);
        assert_eq!(cant_change(&open(&path, None)), None, "{ending}");
    }
}

/// Programs that stream don't know the sizes before the data, and some files are larger than
/// the old format could tell.
#[test]
#[ignore = "writes 13 GB"]
fn a_zip_beyond_4_gb_can_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zip");
    let new = dir.path().join("new");
    fs::write(&new, "new").unwrap();
    python(
        "
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'w', zipfile.ZIP_STORED) as z:
    z.writestr('first', b'first')
    with z.open(zipfile.ZipInfo('large'), 'w', force_zip64=True) as f:
        for i in range(4200): f.write(bytes([i % 251]) * (1 << 20))
    z.writestr('last', b'last')
",
        &[&path],
    );
    change_it(&path, None, &add(&new, "")).unwrap();
    assert!(nanazip("t", &path, "").0);
    change_it(&path, None, &delete(&["large"])).unwrap();
    assert!(nanazip("t", &path, "").0);
    let archive = open(&path, None);
    assert_eq!(names(&path, None), ["first", "last", "new"]);
    assert!(archive.entries().iter().all(|e| matches!(e.kind, EntryKind::File { .. })));
}

/// The window lists first what is added, and may give some of it another name.
#[test]
fn single_items_are_added_under_the_name_they_get() {
    TYPES.par_iter().for_each(|ending| {
        let dir = tempfile::tempdir().unwrap();
        let (src, new) = (dir.path().join("src"), dir.path().join("new"));
        let out = dir.path().join(format!("a.{ending}"));
        write_tree(&src);
        pack_as(&[src], &out, None);
        for (name, text) in [("new/a.txt", "a"), ("new/deep/left out.txt", "no")] {
            fs::create_dir_all(dir.path().join(name).parent().unwrap()).unwrap();
            fs::write(dir.path().join(name), text).unwrap();
        }
        let listed = scan::list_into(&[(new.clone(), "Folder".into())], &[], &()).unwrap();
        let listed: Vec<_> =
            listed.items.into_iter().map(|item| (item.stored.clone(), item)).collect();
        let item = |name: &str, stored: &str| {
            let (_, item) = listed.iter().find(|(listed, _)| listed == name).unwrap();
            ScanItem { stored: stored.into(), ..item.clone() }
        };
        // Grown since it was listed.
        fs::write(new.join("a.txt"), "grown").unwrap();
        let add_as =
            vec![item("Folder/new/a.txt", "folder/b (2).txt"), item("Folder/new/deep", "deep")];
        let changes = Changes { add_as, ..Default::default() };
        assert!(check_changes(open(&out, None).entries(), &changes).is_ok());
        let report = change_it(&out, None, &changes).unwrap();
        assert_eq!(report.added, 1, "{ending}");
        let names = names(&out, None);
        assert!(names.contains(&"Folder/b (2).txt".into()), "{ending}: {names:?}");
        assert!(names.contains(&"deep".into()) && !names.iter().any(|n| n.contains("left out")));
        let to = dir.path().join("out");
        extract(&open(&out, None), &to, &ExtractOptions::default(), &()).unwrap();
        assert_eq!(fs::read(to.join("Folder/b (2).txt")).unwrap(), b"grown");
        // If it is gone, nothing changes.
        let before = fs::read(&out).unwrap();
        fs::remove_file(new.join("a.txt")).unwrap();
        let changes = Changes { add_as: vec![item("Folder/new/a.txt", "x")], ..changes };
        let Err(Error::Io { path, .. }) = change_it(&out, None, &changes) else { panic!() };
        assert_eq!(path, new.join("a.txt"));
        assert_eq!(fs::read(&out).unwrap(), before);
    });
}

#[test]
fn a_changed_archive_is_opened_again_without_asking() {
    for (name, key) in [
        ("a.zipit", None),
        ("a.zip", Some("pä55")),
        ("b.zipit", Some("pä55")),
        ("a.7z", Some("pä55")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join(name));
        write_tree(&src);
        pack_as(&[src], &out, key);
        let old = open(&out, key);
        if let Some(key) = key {
            old.unlock(&password(key)).unwrap();
        }
        change(&old, &delete(&["private.txt"]), &options(), &()).unwrap();
        let new = old.reopen().unwrap();
        assert!(!new.locked(), "{name}");
        assert_eq!(new.entries().len(), old.entries().len() - 1);
        change(&new, &delete(&["keep.txt"]), &options(), &()).unwrap();
    }
}

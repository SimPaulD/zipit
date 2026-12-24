//! Archives of other types, made by zipit and read by the programs people have. Needs `7z`
//! (NanaZip or 7-Zip), Python and Windows' own `tar`.

mod common;

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant, UNIX_EPOCH};

use common::*;
use rayon::prelude::*;
use zipit_core::{
    Archive, Error, ExtractOptions, Mode, PackKind, PackOptions, PackReport, Password, Progress,
    extract, pack, test_archive,
};
use zipit_testkit::{
    SMALL_TREE_DATE, check_small_tree, clear_readonly, compare_trees, hex_noise, noise,
    sample_tree, small_tree, write_small_tree,
};

const ENDINGS: [&str; 7] = ["zip", "7z", "tar", "tar.gz", "tar.bz2", "tar.xz", "tar.zst"];
const MODES: [Mode; 3] = [Mode::Fast, Mode::Balanced, Mode::Max];
/// Has a letter of old encodings, one that they lack, and one outside of the first 65,536.
const PASSWORD: &str = "pä55 ț🔑";

fn password(text: &str) -> Password {
    Password::new(text.to_owned())
}

fn options(out: &Path, mode: Mode) -> PackOptions {
    // Many tests run at the same time.
    let (threads, memory_limit) = (4, 1 << 30);
    let kind = PackKind::from_name(out).unwrap();
    PackOptions { kind, threads, memory_limit, ..PackOptions::new(mode) }
}

fn pack_all(input: &Path, out: &Path, opts: &PackOptions) -> PackReport {
    let report = pack(&[input.to_path_buf()], out, opts, &()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    report
}

/// Returns whether it went well, and what it said.
fn run(program: &str, args: &[&str], paths: &[&Path]) -> (bool, String) {
    let output = Command::new(program).args(args).args(paths).output();
    let output = output.unwrap_or_else(|e| panic!("these tests need {program}: {e}"));
    let text = [output.stdout, output.stderr].concat();
    (output.status.success(), String::from_utf8_lossy(&text).into_owned())
}

fn nanazip(command: &str, archive: &Path, password: &str) -> (bool, String) {
    // Without one it would wait for somebody to type.
    run("7z", &[command, "-sccUTF-8", &format!("-p{password}")], &[archive])
}

/// Extracts with NanaZip, which checks everything on the way.
fn nanazip_extract(archive: &Path, password: &str, dest: &Path) {
    // It unpacks a compressed tar in two steps.
    let is_compressed = Path::new(archive.file_stem().unwrap()).extension().is_some();
    let step = tempfile::tempdir().unwrap();
    let archive = &if is_compressed {
        let options = [format!("-o{}", step.path().display())];
        let (ok, text) = run("7z", &["x", "-y", &options[0]], &[archive]);
        assert!(ok, "{text}");
        step.path().join(listing(step.path()).remove(0))
    } else {
        archive.to_path_buf()
    };
    let options = [&*format!("-p{password}"), &format!("-o{}", dest.display())];
    let (ok, text) = run("7z", &["x", "-y", options[0], options[1]], &[archive]);
    assert!(ok, "{text}");
}

fn zipit_extract(archive: &Path, key: Option<&str>, dest: &Path) {
    let archive = Archive::open_with(archive, key.map(password).as_ref(), &()).unwrap();
    assert!(archive.left_out().is_empty(), "{:?}", archive.left_out());
    assert_eq!(test_archive(&archive, &()).unwrap(), []);
    let report = extract(&archive, dest, &ExtractOptions::default(), &()).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
}

fn windows_extract(archive: &Path, dest: &Path) {
    fs::create_dir(dest).unwrap();
    let tar = r"C:\Windows\System32\tar.exe";
    let (ok, text) = run(tar, &["-xf"], &[archive, Path::new("-C"), dest]);
    assert!(ok, "{text}");
}

/// Compares names, bytes and dates with the folder that was packed.
fn python_reads(archive: &Path, folder: &Path) {
    const SCRIPT: &str = r#"
import os, sys, time, zipfile
archive, root = sys.argv[1:]
files, folders = set(), set()
for folder, inside, names in os.walk(root):
    name = os.path.relpath(folder, root).replace("\\", "/") + "/" if folder != root else ""
    folders.update(name + other + "/" for other in inside)
    files.update(name + other for other in names)
with zipfile.ZipFile(archive) as z:
    names = z.namelist()
    assert len(names) == len(set(names)), "a name is there twice"
    assert set(names) == files | folders, set(names) ^ (files | folders)
    for item in z.infolist():
        path = os.path.join(root, item.filename.rstrip("/").replace("/", "\\"))
        date = time.mktime(item.date_time + (0, 0, -1))
        assert abs(date - os.path.getmtime(path)) <= 2, (item.filename, item.date_time)
        if item.filename in files:
            with z.open(item) as packed, open(path, "rb") as original:
                while data := original.read(1 << 20):
                    assert packed.read(len(data)) == data, item.filename
                assert packed.read(1) == b"", item.filename
"#;
    // In this form, names can be longer than 260 letters.
    let folder = fs::canonicalize(folder).unwrap();
    let (ok, text) = run("python", &["-I", "-X", "utf8", "-c", SCRIPT], &[archive, &folder]);
    assert!(ok, "{text}");
}

/// Reads the archive with zipit and NanaZip, and with Python if it can.
fn everybody_reads(archive: &Path, key: Option<&str>, folder: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let (ours, theirs) = (dir.path().join("zipit"), dir.path().join("nanazip"));
    std::thread::scope(|s| {
        s.spawn(|| {
            zipit_extract(archive, key, &ours);
            assert_eq!(compare_trees(folder, &ours), Ok(()), "zipit");
        });
        s.spawn(|| {
            nanazip_extract(archive, key.unwrap_or(""), &theirs);
            assert_eq!(compare_trees(folder, &theirs), Ok(()), "NanaZip");
        });
        match PackKind::from_name(archive) {
            Some(PackKind::Zip) if key.is_none() => {
                s.spawn(|| python_reads(archive, folder));
            }
            Some(PackKind::Zip | PackKind::SevenZip) => {}
            _ => {
                s.spawn(|| {
                    let dest = dir.path().join("windows");
                    windows_extract(archive, &dest);
                    assert_eq!(compare_trees(folder, &dest), Ok(()), "Windows");
                });
            }
        }
    });
    clear_readonly(dir.path());
}

/// Every kind of name, and files on both sides of the size of a piece.
fn mixed_tree(root: &Path) {
    write_small_tree(root);
    let text = |n: usize| (0..n / 8).flat_map(|i| format!("{:07} ", i * i % 9973).into_bytes());
    for (name, data) in [
        ("🎮 game/🔑.txt", b"emoji".to_vec()),
        ("ț/ß.txt", b"letters".to_vec()),
        ("just one piece.txt", text(1 << 20).collect()),
        ("a bit more.txt", text((1 << 20) + 8).collect()),
        ("large.txt", text(5_000_000).collect()),
        ("large noise", noise("large", 3_333_333)),
        ("noise", noise("small", 100_001)),
        ("picture.png", [b"\x89PNG\r\n\x1a\n".to_vec(), noise("png", 2_500_000)].concat()),
        ("program.exe", [b"MZ".to_vec(), hex_noise("program", 200_000)].concat()),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
}

#[test]
fn everybody_reads_our_archives() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    sample_tree(&src);
    ["zip", "7z"].par_iter().for_each(|ending| {
        MODES.par_iter().for_each(|&mode| {
            let out = dir.path().join(format!("{mode:?}.{ending}"));
            let report = pack_all(&src, &out, &options(&out, mode));
            assert!(report.packed_bytes < 61_000_000, "{mode:?}: {}", report.packed_bytes);
            everybody_reads(&out, None, &src);
        });
    });
    clear_readonly(dir.path());
}

#[test]
fn everybody_reads_our_tar_files() {
    let dir = tempfile::tempdir().unwrap();
    let (src, small) = (dir.path().join("src"), dir.path().join("small"));
    sample_tree(&src);
    // The format has no place for these.
    clear_readonly(&src);
    fs::remove_file(src.join("hidden.txt")).unwrap();
    mixed_tree(&small);
    ENDINGS[2..].par_iter().for_each(|ending| {
        // The others take long for it.
        if ["tar", "tar.gz", "tar.zst"].contains(ending) {
            let out = dir.path().join(format!("a.{ending}"));
            let report = pack_all(&src, &out, &options(&out, Mode::Fast));
            let most = if *ending == "tar" { 82_000_000 } else { 61_000_000 };
            assert!(report.packed_bytes < most, "{ending}: {}", report.packed_bytes);
            everybody_reads(&out, None, &src);
        }
        MODES.par_iter().for_each(|&mode| {
            let out = dir.path().join(format!("{mode:?}.{ending}"));
            pack_all(&small, &out, &options(&out, mode));
            everybody_reads(&out, None, &small);
        });
    });
}

/// Also those that come in several pieces, and one that is an archive itself.
#[test]
fn a_single_file_can_be_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, data: &[u8]| {
        fs::write(dir.path().join(name), data).unwrap();
        zipit_testkit::set_modified(&dir.path().join(name), UNIX_EPOCH + SMALL_TREE_DATE);
        dir.path().join(name)
    };
    let mut tar = Tar::default();
    tar.file("inside.txt", b"inside").file("again.txt", b"again");
    let files = [
        file("notes.txt", &small_tree()["notes.txt"]),
        file("empty", b""),
        file("large.txt", &hex_noise("large", 20_000_000)),
        file("old.tar", &tar.end()),
        file("ț.png", &noise("png", 1 << 20)),
    ];
    files.par_iter().for_each(|file| {
        let want = fs::read(file).unwrap();
        ["gz", "bz2", "xz", "zst"].par_iter().for_each(|ending| {
            let name = file.file_name().unwrap().to_str().unwrap();
            // As `.tar.gz`, it would become an archive with an archive.
            let name = name.trim_end_matches(".tar");
            let out = dir.path().join(format!("{name}.{ending}"));
            // Strong modes take very long for random digits, in every program. Fast ones cut
            // the file into several pieces as well.
            let mode = if want.len() > 10_000_000 { Mode::Fast } else { Mode::Balanced };
            let report = pack_all(file, &out, &options(&out, mode));
            assert_eq!((report.files, report.raw_bytes), (1, want.len() as u64));
            let theirs = Command::new("7z").args(["x", "-so"]).arg(&out).output().unwrap();
            assert!(theirs.stdout == want, "NanaZip: {name}.{ending}");
            if *ending != "zst" {
                let script = "import bz2, gzip, lzma, sys
read = {'gz': gzip, 'bz2': bz2, 'xz': lzma}[sys.argv[2]].open(sys.argv[1]).read()
sys.stdout.buffer.write(read)";
                let args = ["-I", "-c", script, out.to_str().unwrap(), ending];
                let python = Command::new("python").args(args).output().unwrap();
                assert!(python.stdout == want, "Python: {name}.{ending}");
            }
        });
    });
    let (_, list) = run("7z", &["l", "-slt"], &[&dir.path().join("notes.txt.gz")]);
    assert!(list.contains("\nPath = notes.txt\r\n"), "{list}");
    assert!(list.contains("\nModified = 2021-03-04 "), "{list}");
}

#[test]
fn what_a_type_cannot_do_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    tiny_tree(&src);
    let refused = |inputs: &[PathBuf], name: &str, key: Option<&str>| {
        let out = dir.path().join(name);
        let opts = PackOptions { password: key.map(password), ..options(&out, Mode::Fast) };
        let error = pack(inputs, &out, &opts, &()).unwrap_err().to_string();
        assert_eq!(listing(dir.path()), ["src"]);
        error
    };
    let file = src.join("a.txt");
    for name in ["a.tar", "a.tar.gz", "a.gz", "a.zst"] {
        let error = refused(std::slice::from_ref(&file), name, Some("secret"));
        assert_eq!(error, "only .zipit, .7z and .zip files can have a password");
    }
    for ending in ["gz", "bz2", "xz", "zst"] {
        let want = format!("a .{ending} file holds a single file. Choose .tar.{ending}");
        let two = [file.clone(), src.join("sub/c.txt")];
        for inputs in [std::slice::from_ref(&src), &[src.join("sub/empty")], &two] {
            assert_eq!(refused(inputs, &format!("a.{ending}"), None), want);
        }
    }
    // There is nothing without its only file.
    let _hold = File::options().read(true).share_mode(0).open(&file).unwrap();
    assert!(refused(&[file], "a.gz", None).contains("a.txt"));
}

#[test]
fn an_empty_folder_fits_into_every_type() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    for ending in ENDINGS {
        let out = dir.path().join(format!("a.{ending}"));
        assert_eq!(pack_all(&src, &out, &options(&out, Mode::Fast)).files, 0, "{ending}");
        assert_eq!(Archive::open(&out).unwrap().entries().len(), 0, "{ending}");
        assert!(nanazip("t", &out, "").0, "{ending}");
    }
}

#[test]
fn a_7z_compresses_each_kind_of_file_its_own_way() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.7z"));
    mixed_tree(&src);
    // Larger than a block of this mode.
    fs::write(src.join("huge.txt"), hex_noise("huge", 40_000_000)).unwrap();
    fs::write(src.join("huge.jpg"), [b"\xff\xd8\xff", &noise("jpg", 17_000_000)[..]].concat())
        .unwrap();
    let report = pack_all(&src, &out, &options(&out, Mode::Fast));
    assert_eq!(report.files, 16);
    everybody_reads(&out, None, &src);
    let (_, list) = run("7z", &["l", "-slt", "-sccUTF-8"], &[&out]);
    for (name, method) in [
        ("large noise", "Copy"),
        ("picture.png", "Copy"),
        ("huge.jpg", "Copy"),
        ("large.txt", "LZMA2"),
        ("huge.txt", "LZMA2"),
        ("program.exe", "BCJ LZMA2"),
    ] {
        assert!(method_in(&list, name).starts_with(method), "{name}: {}", method_in(&list, name));
    }
}

/// From what NanaZip says about each file.
fn method_in<'a>(list: &'a str, name: &str) -> &'a str {
    let at = list.find(&format!("Path = {name}\r\n")).unwrap_or_else(|| panic!("{list}"));
    list[at..].split("Method = ").nth(1).unwrap().lines().next().unwrap()
}

#[test]
fn a_zip_holds_every_name_and_size() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zip"));
    mixed_tree(&src);
    let report = pack_all(&src, &out, &options(&out, Mode::Balanced));
    assert_eq!(report.files, 14);
    everybody_reads(&out, None, &src);
    // What can't shrink is stored as it is.
    let (_, list) = run("7z", &["l", "-slt", "-sccUTF-8"], &[&out]);
    for (name, method) in [
        ("large noise", "Store"),
        ("noise", "Store"),
        ("picture.png", "Store"),
        ("large.txt", "Deflate"),
        ("notes.txt", "Deflate"),
    ] {
        assert_eq!(method_in(&list, name), method, "{name}");
    }
}

#[test]
fn windows_reads_our_zip_files() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zip"));
    let dest = dir.path().join("dest");
    write_small_tree(&src);
    pack_all(&src, &out, &options(&out, Mode::Max));
    windows_extract(&out, &dest);
    assert_eq!(check_small_tree(&dest, Duration::from_secs(2)), Ok(()));
}

#[test]
#[ignore = "takes long and needs 5 GB"]
fn an_archive_holds_a_file_larger_than_4_gb() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    File::create(src.join("zeros")).unwrap().set_len(4_500_000_000).unwrap();
    fs::write(src.join("zz after"), "after").unwrap();
    for (ending, key) in [("zip", None), ("zip", Some(PASSWORD)), ("7z", Some(PASSWORD))] {
        let out = dir.path().join(format!("{}.{ending}", key.is_some()));
        let opts = PackOptions { password: key.map(password), ..options(&out, Mode::Fast) };
        let report = pack_all(&src, &out, &opts);
        assert_eq!(report.raw_bytes, 4_500_000_005);
        let (ok, text) = nanazip("t", &out, key.unwrap_or(""));
        assert!(ok && text.contains("4500000005"), "{text}");
        if key.is_none() {
            python_reads(&out, &src);
        }
    }
}

#[test]
fn a_password_protects_a_zip() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.zip"));
    mixed_tree(&src);
    let opts = PackOptions { password: Some(password(PASSWORD)), ..options(&out, Mode::Balanced) };
    pack_all(&src, &out, &opts);
    everybody_reads(&out, Some(PASSWORD), &src);

    let (_, list) = run("7z", &["l", "-slt", "-sccUTF-8"], &[&out]);
    let methods: Vec<_> = list.lines().filter_map(|line| line.strip_prefix("Method = ")).collect();
    let with_content = 13;
    assert_eq!(methods.iter().filter(|m| m.contains("AES-256")).count(), with_content, "{list}");
    refuses_wrong_passwords(&out);
    // Two archives of the same files have nothing in common that could be compared.
    let again = dir.path().join("b.zip");
    pack_all(&src, &again, &opts);
    assert!(fs::read(&out).unwrap() != fs::read(&again).unwrap());
}

fn refuses_wrong_passwords(archive: &Path) {
    for wrong in ["", "pä55 ț", "pa55 t"] {
        assert!(!nanazip("t", archive, wrong).0, "NanaZip accepts {wrong:?}");
        if !wrong.is_empty() {
            let result = Archive::open_with(archive, Some(&password(wrong)), &());
            assert!(matches!(result, Err(Error::WrongPassword)), "{wrong:?}");
        }
    }
}

#[test]
fn a_password_hides_even_the_names_in_a_7z() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.7z"));
    mixed_tree(&src);
    fs::write(src.join("huge.txt"), hex_noise("huge", 20_000_000)).unwrap();
    let key = Some(password(PASSWORD));
    let opts = PackOptions { password: key.clone(), ..options(&out, Mode::Fast) };
    pack_all(&src, &out, &opts);
    everybody_reads(&out, Some(PASSWORD), &src);
    refuses_wrong_passwords(&out);
    assert!(matches!(Archive::open(&out), Err(Error::PasswordNeeded)));
    let (ok, list) = nanazip("l", &out, "");
    assert!(!ok && !list.contains("notes.txt"), "{list}");
    let (ok, list) = run("7z", &["l", "-slt", &format!("-p{PASSWORD}")], &[&out]);
    let methods: Vec<_> = list.lines().filter_map(|line| line.strip_prefix("Method = ")).collect();
    assert!(ok && methods.iter().all(|m| m.is_empty() || m.contains("7zAES")), "{methods:?}");

    // Names are secrets too if there is nothing else.
    let (names, out) = (dir.path().join("names"), dir.path().join("b.7z"));
    fs::create_dir_all(names.join("secret folder")).unwrap();
    pack_all(&names, &out, &PackOptions { password: key, ..options(&out, Mode::Fast) });
    assert!(matches!(Archive::open(&out), Err(Error::PasswordNeeded)));
    everybody_reads(&out, Some(PASSWORD), &names);
}

/// Keeps a part of a file locked, so that reading fails in the middle.
struct Locked(std::process::Child);

impl Locked {
    fn at(path: &Path, at: u64) -> Self {
        const SCRIPT: &str = "import msvcrt, sys
file = open(sys.argv[1], 'r+b')
file.seek(int(sys.argv[2]))
msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1000)
print('locked', flush=True)
sys.stdin.read()";
        let mut python = Command::new("python")
            .args(["-I", "-c", SCRIPT])
            .args([path.as_os_str(), at.to_string().as_ref()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0; 6];
        std::io::Read::read_exact(python.stdout.as_mut().unwrap(), &mut said).unwrap();
        Self(python)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

#[test]
fn what_cannot_be_read_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    mixed_tree(&src);
    fs::write(src.join("huge.txt"), hex_noise("huge", 24_000_000)).unwrap();
    fs::write(src.join("huge.jpg"), [b"\xff\xd8\xff", &noise("jpg", 24_000_000)[..]].concat())
        .unwrap();
    let half = [
        Locked::at(&src.join("large.txt"), 3_500_000),
        Locked::at(&src.join("huge.txt"), 20_000_000),
        Locked::at(&src.join("huge.jpg"), 20_000_000),
    ];
    let closed = [src.join("notes.txt"), src.join("large noise")];
    let open = |path: &PathBuf| File::options().read(true).share_mode(0).open(path).unwrap();
    let holds: Vec<_> = closed.iter().map(open).collect();
    let names = ["huge.jpg", "huge.txt", "large noise", "large.txt", "notes.txt"]
        .map(|name| src.join(name));
    ENDINGS.par_iter().for_each(|ending| {
        let out = dir.path().join(format!("a.{ending}"));
        let opts = options(&out, Mode::Fast);
        let report = pack(std::slice::from_ref(&src), &out, &opts, &()).unwrap();
        let mut skipped: Vec<_> = report.skipped.iter().map(|s| s.path.clone()).collect();
        skipped.sort();
        assert_eq!(skipped, names, "{ending}");
        assert_eq!(report.files, 11);
    });
    drop((half, holds));
    names.iter().for_each(|path| fs::remove_file(path).unwrap());
    ENDINGS.par_iter().for_each(|ending| {
        let out = dir.path().join(format!("a.{ending}"));
        everybody_reads(&out, None, &src);
        // Nothing of them stays behind either. The compressed ones have other pieces.
        if ending.starts_with("tar.") {
            return;
        }
        let without = dir.path().join(format!("b.{ending}"));
        pack_all(&src, &without, &options(&without, Mode::Fast));
        assert!(fs::read(&out).unwrap() == fs::read(&without).unwrap(), "{ending}");
    });
}

/// Cancels once this much is done, and remembers when that was.
struct CancelFrom {
    bytes: u64,
    since: OnceLock<Instant>,
}

impl Progress for CancelFrom {
    fn update(&self, done: u64, total: u64, _: u64) {
        self.working(done, total);
    }

    fn working(&self, done: u64, _: u64) {
        if done >= self.bytes {
            self.since.get_or_init(Instant::now);
        }
    }

    fn cancelled(&self) -> bool {
        if self.bytes == 0 {
            self.since.get_or_init(Instant::now);
        }
        self.since.get().is_some()
    }
}

#[test]
fn cancelling_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (many, huge) = (dir.path().join("many"), dir.path().join("huge"));
    mixed_tree(&many);
    // Larger than a block. In Max, most types take many times longer than the test allows.
    fs::write(&huge, hex_noise("huge", 280_000_000)).unwrap();
    for ending in ENDINGS {
        let out = dir.path().join(format!("a.{ending}"));
        for (src, from) in [(&many, 0), (&many, 1), (&huge, 1)] {
            let cancel = CancelFrom { bytes: from, since: OnceLock::new() };
            let result = pack(std::slice::from_ref(src), &out, &options(&out, Mode::Max), &cancel);
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            let waited = cancel.since.get().unwrap().elapsed();
            assert!(waited < Duration::from_secs(10), "{ending} from {from}: {waited:?}");
            assert_eq!(listing(dir.path()), ["huge", "many"]);
        }
    }
}

/// They don't shrink alone, so a look at a few pieces isn't enough.
#[test]
fn a_7z_stores_equal_pictures_once() {
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("src"), dir.path().join("a.7z"));
    fs::create_dir(&src).unwrap();
    for (name, seed, len) in [("1.jpg", "a", 5 << 20), ("2.jpg", "b", 3 << 20)] {
        fs::write(src.join(name), zipit_testkit::noise(seed, len)).unwrap();
    }
    fs::copy(src.join("1.jpg"), src.join("3.jpg")).unwrap();
    let opts = PackOptions { kind: PackKind::SevenZip, ..PackOptions::new(Mode::Fast) };
    let report = pack(&[src], &out, &opts, &()).unwrap();
    assert!(report.packed_bytes < 9 << 20, "{}", report.packed_bytes);
}

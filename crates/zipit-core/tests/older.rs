//! `.cpio`, `.deb`, `.rpm`, `.lzh` and `.arj`.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use zipit_core::format::EntryKind;
use zipit_core::{Archive, Error, ExtractOptions, Kind, Skipped, extract, test_archive};
use zipit_testkit::{check_small_tree, small_tree, write_small_tree};

type Files = BTreeMap<String, Vec<u8>>;

fn fixtures(folder: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(folder)
}

/// The files, and folders with a `/` at their end.
fn extracted(name: &str, bytes: &[u8]) -> Result<(Files, Vec<Skipped>), Error> {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join(name), dir.path().join("out"));
    fs::write(&path, bytes).unwrap();
    let archive = Archive::open(&path)?;
    let skipped = extract(&archive, &dest, &ExtractOptions::default(), &())?.skipped;
    let mut files = Files::new();
    for item in walkdir::WalkDir::new(&dest).min_depth(1) {
        let item = item.unwrap();
        let name = item.path().strip_prefix(&dest).unwrap().to_str().unwrap().replace('\\', "/");
        if item.file_type().is_dir() {
            files.insert(name + "/", Vec::new());
        } else {
            files.insert(name, fs::read(item.path()).unwrap());
        }
    }
    Ok((files, skipped))
}

fn reasons(skipped: &[Skipped]) -> Vec<(&str, &str)> {
    skipped.iter().map(|item| (item.path.to_str().unwrap(), item.reason.as_str())).collect()
}

/// Packs `small_tree` with the `tar` of Windows.
fn windows_tar(options: &[&str]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let (tree, out) = (dir.path().join("tree"), dir.path().join("out"));
    write_small_tree(&tree);
    let mut command = std::process::Command::new(r"C:\Windows\System32\tar.exe");
    command.args(options).arg("-cf").arg(&out).arg("-C").arg(&tree).arg(".");
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(out).unwrap()
}

/// A file in a `.cpio`.
#[derive(Clone)]
struct Item<'a> {
    name: &'a str,
    mode: u32,
    /// Files with the same number are the same file.
    inode: u32,
    links: u32,
    data: &'a [u8],
}

const FILE: u32 = 0o100_644;
const FOLDER: u32 = 0o040_755;
const LINK: u32 = 0o120_777;
const PIPE: u32 = 0o010_644;

fn item<'a>(name: &'a str, mode: u32, data: &'a [u8]) -> Item<'a> {
    Item { name, mode, inode: 0, links: 1, data }
}

fn padded(mut bytes: Vec<u8>, to: usize) -> Vec<u8> {
    bytes.resize(bytes.len().next_multiple_of(to), 0);
    bytes
}

const DATE: u32 = 1_600_000_000;

/// The newer form, which `.rpm` files have.
fn newc(items: &[Item]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items.iter().chain([&item("TRAILER!!!", 0, b"")]) {
        let (len, name_len) = (item.data.len() as u32, item.name.len() as u32 + 1);
        let numbers = [item.inode, item.mode, 0, 0, item.links, DATE, len, 8, 1, 0, 0, name_len, 0];
        out.extend(b"070701");
        out.extend(numbers.iter().flat_map(|number| format!("{number:08x}").into_bytes()));
        out.extend(item.name.bytes().chain([0]));
        out = padded(out, 4);
        out.extend(item.data);
        out = padded(out, 4);
    }
    out
}

/// The oldest form, with numbers of 2 bytes in the order of the PC that made it.
fn binary(items: &[Item], bytes: fn(u16) -> [u8; 2]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items.iter().chain([&item("TRAILER!!!", 0, b"")]) {
        let len = item.data.len() as u32;
        let numbers = [
            0o070_707,
            1,
            item.inode as u16,
            item.mode as u16,
            0,
            0,
            item.links as u16,
            0,
            (DATE >> 16) as u16,
            DATE as u16,
            item.name.len() as u16 + 1,
            (len >> 16) as u16,
            len as u16,
        ];
        out.extend(numbers.iter().flat_map(|&number| bytes(number)));
        out.extend(item.name.bytes().chain([0]));
        out = padded(out, 2);
        out.extend(item.data);
        out = padded(out, 2);
    }
    out
}

/// What a `.deb` is made of.
fn ar(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, data) in members {
        let len = data.len();
        out.extend(
            format!("{name:<16}{DATE:<12}{:<6}{:<6}{:<8}{len:<10}`\n", 0, 0, 100_644).bytes(),
        );
        out.extend(*data);
        out = out.into_iter().chain((len % 2 == 1).then_some(b'\n')).collect();
    }
    out
}

fn deb(name: &str, data: &[u8]) -> Vec<u8> {
    ar(&[("debian-binary", b"2.0\n"), ("control.tar.gz", &gz(b"odd")), (name, data)])
}

fn rpm(payload: &[u8]) -> Vec<u8> {
    let mut out = b"\xed\xab\xee\xdb\x03\0".to_vec();
    out.resize(96, 0);
    for (count, len) in [(1u32, 9u32), (2, 7)] {
        out.extend(b"\x8e\xad\xe8\x01\0\0\0\0");
        out.extend([count, len].iter().flat_map(|number| number.to_be_bytes()));
        out.resize(out.len() + 16 * count as usize + len as usize, 0x55);
        // Only the first of the two ends at a multiple of 8.
        if count == 1 {
            out = padded(out, 8);
        }
    }
    out.extend(payload);
    out
}

fn lzma(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let options = lzma_rust2::LzmaOptions::with_preset(3);
    let mut writer = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &options, None).unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap()
}

fn xz(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let options = lzma_rust2::XzOptions::with_preset(3);
    let mut writer = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
    writer.write_all(data).unwrap();
    writer.finish().unwrap()
}

fn check(name: &str, bytes: &[u8], kind: Kind) {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join(name), dir.path().join("out"));
    fs::write(&path, bytes).unwrap();
    let archive = Archive::open(&path).unwrap();
    assert_eq!(archive.kind(), kind, "{name}");
    assert!(test_archive(&archive, &()).unwrap().is_empty(), "{name}");
    let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
    assert!(report.skipped.is_empty(), "{name}: {:?}", report.skipped);
    check_small_tree(&dest, Duration::from_secs(2)).unwrap_or_else(|e| panic!("{name}: {e}"));
}

#[test]
fn cpio_and_packages_of_other_programs() {
    // `the_samples_of_cpio_and_packages` tests the same in any case.
    if windows_tar_is_broken() {
        return;
    }
    let old = windows_tar(&["--format", "cpio", "--options", "hdrcharset=UTF-8"]);
    let new = windows_tar(&["--format", "newc", "--options", "hdrcharset=UTF-8"]);
    let bin = windows_tar(&["--format", "bin", "--options", "hdrcharset=UTF-8"]);
    for (i, bytes) in [&old, &new, &bin].into_iter().enumerate() {
        check(&format!("{i}.cpio"), bytes, Kind::Cpio);
    }
    let tar = windows_tar(&["--format", "pax"]);
    for (name, data) in [
        ("data.tar", tar.clone()),
        ("data.tar.gz", gz(&tar)),
        ("data.tar.xz/", xz(&tar)),
        ("data.tar.zst", zstd::encode_all(&tar[..], 1).unwrap()),
        ("data.tar.lzma", lzma(&tar)),
    ] {
        check("a.deb", &deb(name, &data), Kind::Deb);
    }
    for payload in
        [new.clone(), gz(&new), xz(&new), zstd::encode_all(&new[..], 1).unwrap(), lzma(&new)]
    {
        check("a.rpm", &rpm(&payload), Kind::Rpm);
    }
    // Only the name says what this is.
    check("a.tar.lzma", &lzma(&tar), Kind::Lzma);
    let (files, _) = extracted("notes.txt.lzma", &lzma(b"notes")).unwrap();
    assert_eq!(files, Files::from([("notes.txt".into(), b"notes".to_vec())]));
}

/// Made once by the `tar` of Windows, for machines where that doesn't work.
#[test]
fn the_samples_of_cpio_and_packages() {
    let samples = [
        ("octal.cpio.xz", Kind::Cpio),
        ("binary.cpio.xz", Kind::Cpio),
        ("package.deb", Kind::Deb),
        ("package.rpm", Kind::Rpm),
    ];
    for (name, kind) in samples {
        let mut bytes = fs::read(fixtures("unix").join(name)).unwrap();
        if kind == Kind::Cpio {
            let mut raw = Vec::new();
            let mut packed = lzma_rust2::XzReader::new(&bytes[..], true);
            std::io::Read::read_to_end(&mut packed, &mut raw).unwrap();
            bytes = raw;
        }
        check(name.trim_end_matches(".xz"), &bytes, kind);
    }
}

#[test]
fn what_a_cpio_can_hold() {
    let same = |name, data| Item { inode: 7, links: 3, ..item(name, FILE, data) };
    let items = [
        item(".", FOLDER, b""),
        item("./folder", FOLDER, b""),
        same("folder/1", b""),
        item("folder/empty", FILE, b""),
        same("folder/2", b""),
        item("/k\u{e4}se", FILE, b"cheese"),
        same("folder/3", b"the same"),
        item("folder/link", LINK, "..//k\u{e4}se".as_bytes()),
        item("folder/pipe", PIPE, b""),
        // Said to have several names, but this is the only one here.
        Item { inode: 8, links: 2, ..item("alone", FILE, b"") },
        // The data can also come first.
        Item { inode: 9, links: 2, ..item("x", FILE, b"odd") },
        Item { inode: 9, links: 2, ..item("y", FILE, b"") },
    ];
    for bytes in [newc(&items), binary(&items, u16::to_le_bytes), binary(&items, u16::to_be_bytes)]
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.cpio");
        fs::write(&path, &bytes).unwrap();
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.kind(), Kind::Cpio);
        let left_out = archive.left_out();
        assert_eq!(reasons(left_out), [("folder/pipe", "Windows doesn't have this type of file")]);
        let link = archive.entries().iter().find(|entry| entry.path == "folder/link").unwrap();
        assert!(
            matches!(&link.kind, EntryKind::Link { target, is_dir: false } if target == "..//k\u{e4}se")
        );
        assert!(
            archive.entries().iter().all(|entry| entry.modified_ns == 1_600_000_000_000_000_000)
        );
        // Not every PC may make links.
        let (files, _) = extracted("a.cpio", &bytes).unwrap();
        for (name, data) in [
            ("folder/1", "the same"),
            ("folder/2", "the same"),
            ("folder/3", "the same"),
            ("folder/empty", ""),
            ("k\u{e4}se", "cheese"),
            ("alone", ""),
            ("x", "odd"),
            ("y", "odd"),
        ] {
            assert_eq!(files.get(name).map(|data| &data[..]), Some(data.as_bytes()), "{name}");
        }
    }
}

/// Those that Linux starts from are often several, one behind the other.
#[test]
fn several_cpio_archives_in_one_file() {
    let one = |name, data| Item { inode: 5, links: 2, ..item(name, FILE, data) };
    let first = newc(&[one("a", b""), one("b", b"first")]);
    let second = newc(&[one("c", b""), one("d", b"second")]);
    let third = binary(&[item("e", FILE, b"third")], u16::to_le_bytes);
    let both = [padded(first.clone(), 512), vec![0; 20_000], second, third].concat();
    for (name, bytes) in [("a.cpio", both.clone()), ("a.rpm", rpm(&gz(&both)))] {
        let (files, skipped) = extracted(name, &bytes).unwrap();
        let want =
            [("a", "first"), ("b", "first"), ("c", "second"), ("d", "second"), ("e", "third")];
        let want = want.map(|(name, data)| (name.to_owned(), data.as_bytes().to_vec()));
        assert_eq!((files, skipped.len()), (Files::from(want), 0), "{name}");
    }
    // What can't be read isn't forgotten.
    let (files, skipped) = extracted("a.cpio", &[first, gz(b"more")].concat()).unwrap();
    assert_eq!(files.len(), 2);
    let why = "something else follows its files, which zipit can't read";
    assert_eq!(reasons(&skipped), [("a.cpio", why)]);
}

#[test]
fn links_and_names_that_lead_outside() {
    let items = [
        item("../up", FILE, b"1"),
        item("out", LINK, b"../../elsewhere"),
        item("absolute", LINK, b"/etc/passwd"),
        item("good", FILE, b"2"),
    ];
    for (name, bytes) in [("a.cpio", newc(&items)), ("a.rpm", rpm(&gz(&newc(&items))))] {
        let (files, skipped) = extracted(name, &bytes).unwrap();
        assert_eq!(files, Files::from([("good".into(), b"2".to_vec())]));
        let mut names: Vec<_> = reasons(&skipped).into_iter().map(|(name, _)| name).collect();
        names.sort_unstable();
        assert_eq!(names, ["../up", "absolute", "out"]);
    }
}

#[test]
fn cut_and_strange_packages() {
    let whole = newc(&[item("first", FILE, b"1"), item("second", FILE, &[2; 3000])]);
    // In the middle of the second file, and without the mark at the end.
    let cut = "the archive is cut short or damaged, so files may be missing";
    for (len, want) in [(1000, vec!["first"]), (whole.len() - 124, vec!["first", "second"])] {
        for (name, bytes) in [("a.cpio", whole[..len].to_vec()), ("a.rpm", rpm(&gz(&whole[..len])))]
        {
            let (files, skipped) = extracted(name, &bytes).unwrap();
            assert!(files.keys().eq(&want), "{name} {len}: {:?}", files.keys());
            assert!(reasons(&skipped).contains(&(name, cut)), "{name} {len}: {skipped:?}");
        }
    }
    // One without files.
    for data in [vec![0; 10240], vec![]] {
        let (files, skipped) = extracted("a.deb", &deb("data.tar.gz", &gz(&data))).unwrap();
        assert!(files.is_empty() && skipped.is_empty(), "{:?} {skipped:?}", files.keys());
    }
    let result = extracted("a.deb", &ar(&[("debian-binary", b"2.0\n")])).err();
    assert!(matches!(result, Some(Error::Damaged(_))), "{result:?}");
    // With files above 4 GB, the names are only in another place.
    let large = [b"07070X00000001".to_vec(), vec![0; 100]].concat();
    let result = extracted("a.rpm", &rpm(&gz(&large))).err();
    assert!(matches!(result, Some(Error::NotSupported(_))), "{result:?}");
    let result = extracted("a.rpm", &rpm(b"something else")).err();
    assert!(matches!(result, Some(Error::NotSupported(_))), "{result:?}");
    // A list of libraries is an `ar` too, but no package.
    let result = extracted("a.lib", &ar(&[("/", b"list"), ("a.obj/", b"code")])).err();
    assert!(matches!(result, Some(Error::NotAnArchive)), "{result:?}");
}

/// 2021-03-04 05:06:08 in the time zone of this PC, and in UTC.
fn sample_dates() -> [i64; 2] {
    let utc = 1_614_834_368_000_000_000;
    let mut local = String::new();
    let script = "[DateTimeOffset]::new([DateTime]'2021-03-04T05:06:08').ToUnixTimeSeconds()";
    let output =
        std::process::Command::new("powershell").args(["-NoProfile", "-Command", script]).output();
    local += str::from_utf8(&output.unwrap().stdout).unwrap().trim();
    [local.parse::<i64>().unwrap() * 1_000_000_000, utc]
}

#[test]
fn lzh_with_every_method() {
    let [local, utc] = sample_dates();
    let notes = small_tree()["notes.txt"].clone();
    for level in 0..3 {
        let name = format!("level{level}.lzh");
        let bytes = fs::read(fixtures("lzh").join(&name)).unwrap();
        let (files, skipped) = extracted(&name, &bytes).unwrap();
        let link = skipped.iter().all(|item| item.path == Path::new("a/link"));
        assert!(link, "{name}: {skipped:?}");
        let mut want = Files::from([
            ("a/".into(), vec![]),
            ("a/b/".into(), vec![]),
            ("empty/".into(), vec![]),
            ("nothing".into(), vec![]),
            ("k\u{e4}se.txt".into(), b"cheese".to_vec()),
        ]);
        let methods = ["0", "1", "4", "5", "6", "7"].iter().skip((level > 0).into());
        want.extend(methods.map(|method| (format!("a/b/{method}.txt"), notes.clone())));
        if let Some(data) = files.get("a/link") {
            want.insert("a/link".into(), data.clone());
        }
        assert!(files.keys().eq(want.keys()), "{name}: {:?}", files.keys());
        assert!(files == want, "{name}");

        let archive = Archive::open(&fixtures("lzh").join(&name)).unwrap();
        assert_eq!(archive.kind(), Kind::Lzh);
        for entry in archive.entries() {
            assert_eq!(entry.modified_ns, if level == 2 { utc } else { local }, "{}", entry.path);
            assert_eq!(entry.readonly, entry.path.starts_with('k'), "{}", entry.path);
        }
        let mut links = archive.entries().iter().filter(|entry| entry.path == "a/link");
        assert_eq!(
            links.next().is_some_and(
                |entry| matches!(&entry.kind, EntryKind::Link { target, .. } if target == "b/5.txt")
            ),
            level == 2
        );
    }
}

#[test]
fn damaged_lzh_files() {
    let good = fs::read(fixtures("lzh/level0.lzh")).unwrap();
    // In the content of `0.txt`.
    let mut bytes = good.clone();
    bytes[20_000] ^= 1;
    let (files, skipped) = extracted("a.lzh", &bytes).unwrap();
    assert_eq!(files.len(), 10);
    let [(path, reason)] = reasons(&skipped)[..] else { panic!("{skipped:?}") };
    assert!(path == "a/b/0.txt" && reason.contains("damaged"), "{reason}");
    // In the middle of it, and right behind it: the mark at the end is often missing.
    let (files, skipped) = extracted("a.lzh", &good[..20_000]).unwrap();
    assert_eq!(files.len(), 5);
    let mut names: Vec<_> = reasons(&skipped).into_iter().map(|(name, _)| name).collect();
    names.sort_unstable();
    assert_eq!(names, ["a.lzh", "a/b/0.txt"]);
    let (files, skipped) = extracted("a.lzh", &good[..good.len() - 1]).unwrap();
    assert!(files.len() == 11 && skipped.is_empty(), "{skipped:?}");
    // A method that nobody knows.
    let at = good.windows(5).position(|text| text == b"-lh4-").unwrap();
    let mut bytes = good;
    (bytes[at + 3], bytes[at - 1]) = (b'9', bytes[at - 1].wrapping_add(5));
    let (files, skipped) = extracted("a.lzh", &bytes).unwrap();
    assert_eq!(files.len(), 10);
    assert_eq!(reasons(&skipped), [("a/b/4.txt", "it is stored in a way zipit can't read yet")]);
}

/// The header of a file in an `.arj`, or of the archive itself.
struct Arj<'a> {
    name: &'a str,
    flags: u8,
    method: u8,
    kind: u8,
    size: u32,
    data: &'a [u8],
}

fn arj(files: &[Arj]) -> Vec<u8> {
    let start = Arj { name: "a.arj", flags: 0, method: 0, kind: 2, size: 0, data: b"" };
    let mut out = Vec::new();
    for file in [&start].into_iter().chain(files) {
        let is_unix = file.name.contains('/');
        let flags = file.flags | if is_unix { 0x10 } else { 0 };
        let mut header = vec![30, 11, 1, 0, flags, file.method, file.kind, 0];
        let date: u32 = (2021 - 1980) << 25 | 3 << 21 | 4 << 16 | 5 << 11 | 6 << 5 | 8 >> 1;
        let sum = crc32fast::hash(file.data);
        let numbers = [date, file.data.len() as u32, file.size, sum, 0x21 << 16, 0];
        header.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        header.truncate(30);
        header.extend(file.name.bytes().chain([0]).chain(*b"a note\0"));
        out.extend([0x60, 0xea]);
        out.extend((header.len() as u16).to_le_bytes());
        out.extend(&header);
        out.extend(crc32fast::hash(&header).to_le_bytes());
        // One more header, which means nothing here.
        out.extend([2, 0, b'x', b'y']);
        out.extend(crc32fast::hash(b"xy").to_le_bytes());
        out.extend([0, 0]);
        out.extend(file.data);
    }
    out.extend([0x60, 0xea, 0, 0]);
    out
}

fn arj_file<'a>(name: &'a str, data: &'a [u8]) -> Arj<'a> {
    Arj { name, flags: 0, method: 0, kind: 0, size: data.len() as u32, data }
}

#[test]
fn arj_with_every_method() {
    let read = |name: &str| fs::read(fixtures("arj").join(name)).unwrap();
    let (stored, _) = extracted("a.arj", &read("stored.arj")).unwrap();
    assert_eq!(stored["LICENSE"].len(), 11357);
    for i in 1..=4 {
        let (files, skipped) = extracted("a.arj", &read(&format!("method{i}.arj"))).unwrap();
        assert!(files == stored && skipped.is_empty(), "{i}: {skipped:?}");
    }
    let (files, skipped) = extracted("a.arj", &read("wrong-crc.arj")).unwrap();
    assert!(files.is_empty());
    let [(path, reason)] = reasons(&skipped)[..] else { panic!("{skipped:?}") };
    assert!(path == "LICENSE" && reason.contains("damaged"), "{reason}");
}

#[test]
fn what_an_arj_can_hold() {
    let bytes = arj(&[
        Arj { kind: 3, ..arj_file("folder", b"") },
        arj_file("folder\\a.txt", b"one"),
        arj_file("other/b.txt", b"two"),
        arj_file("empty", b""),
        Arj { kind: 4, ..arj_file("DISK", b"") },
        Arj { flags: 1, ..arj_file("secret", b"xxx") },
        Arj { flags: 4, ..arj_file("half", b"xxx") },
        Arj { method: 7, ..arj_file("unknown", b"xxx") },
        // Says that it has 4 GB. It must not take that much memory to find out.
        Arj { method: 1, size: u32::MAX, ..arj_file("huge", b"xxx") },
        Arj { method: 4, size: u32::MAX, ..arj_file("huge4", b"xxx") },
        arj_file("last", b"three"),
    ]);
    let (files, skipped) = extracted("a.arj", &bytes).unwrap();
    let want = [
        ("empty", ""),
        ("folder/", ""),
        ("folder/a.txt", "one"),
        ("last", "three"),
        ("other/", ""),
        ("other/b.txt", "two"),
    ];
    let want = want.map(|(name, data)| (name.to_owned(), data.as_bytes().to_vec()));
    assert_eq!(files, Files::from(want));
    let skipped: BTreeMap<_, _> = reasons(&skipped).into_iter().collect();
    assert_eq!(skipped["secret"], "zipit can't read password-protected .arj files");
    assert_eq!(skipped["half"], "it goes on in another file");
    assert_eq!(skipped["unknown"], "it is stored in a way zipit can't read yet");
    assert!(skipped["huge"].contains("damaged") && skipped["huge4"].contains("damaged"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.arj");
    fs::write(&path, &bytes).unwrap();
    let archive = Archive::open(&path).unwrap();
    assert_eq!(archive.kind(), Kind::Arj);
    for entry in archive.entries() {
        assert_eq!(
            (entry.modified_ns, entry.readonly),
            (sample_dates()[0], true),
            "{}",
            entry.path
        );
    }
    // Cut in the header of the last one, and without the mark at the end.
    let (files, skipped) = extracted("a.arj", &bytes[..bytes.len() - 30]).unwrap();
    assert!(!files.contains_key("last") && files.contains_key("empty"));
    assert!(reasons(&skipped).iter().any(|&(name, _)| name == "a.arj"), "{skipped:?}");
}

/// For `hostile.rs`.
#[test]
#[ignore = "makes the samples in fixtures/unix"]
fn make_samples() {
    let utf8 = ["--options", "hdrcharset=UTF-8"];
    let cpio = |format| windows_tar(&["--format", format, utf8[0], utf8[1]]);
    let write = |name: &str, bytes: Vec<u8>| fs::write(fixtures("unix").join(name), bytes).unwrap();
    write("octal.cpio.xz", xz(&cpio("cpio")));
    write("binary.cpio.xz", xz(&cpio("bin")));
    write("notes.txt.lzma", lzma(&small_tree()["notes.txt"]));
    write("package.deb", deb("data.tar.xz", &xz(&windows_tar(&["--format", "pax"]))));
    write("package.rpm", rpm(&gz(&cpio("newc"))));
}

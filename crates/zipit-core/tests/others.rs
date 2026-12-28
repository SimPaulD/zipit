//! Archives made by other programs. `fixtures/README.md` says which, and how.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::*;
use rars::{ArchiveVersion, Builder};
use zipit_core::format::EntryKind;
use zipit_core::{Archive, Error, ExtractOptions, Password, extract, test_archive};
use zipit_testkit::{check_small_tree, noise, write_small_tree};

fn fixtures(folder: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(folder)
}

/// Extracts a sample and compares it with the original.
fn check_sample(path: &Path, password: Option<&str>, tolerance: Duration) -> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("out");
    let password = password.map(|password| Password::new(password.to_owned()));
    let text = |e: Error| e.to_string();
    let archive = Archive::open_with(path, password.as_ref(), &()).map_err(text)?;
    let damaged = test_archive(&archive, &()).map_err(text)?;
    let report = extract(&archive, &dest, &ExtractOptions::default(), &()).map_err(text)?;
    if !damaged.is_empty() || !report.skipped.is_empty() {
        return Err(format!("{damaged:?} {:?}", report.skipped));
    }
    check_small_tree(&dest, tolerance)
}

/// Every sample in the folder whose name `wanted` accepts.
fn samples(folder: &str, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let names = listing(&fixtures(folder)).into_iter().filter(|name| wanted(name));
    let samples: Vec<_> = names.map(|name| fixtures(folder).join(name)).collect();
    assert!(!samples.is_empty(), "no samples in {folder}");
    samples
}

fn check_all(samples: Vec<PathBuf>, password: Option<&str>, tolerance: Duration) {
    let check = |path: &PathBuf| {
        let result = check_sample(path, password, tolerance);
        result.err().map(|e| format!("{}: {e}", path.file_name().unwrap().display()))
    };
    let problems: Vec<_> = samples.iter().filter_map(check).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn tar_files_of_other_programs() {
    check_all(samples("tar", |name| name.contains(".tar")), None, Duration::from_secs(1));
}

#[test]
fn a_compressed_file_is_an_archive_with_one_file() {
    let dir = tempfile::tempdir().unwrap();
    for path in samples("tar", |name| name.starts_with("notes.txt.")) {
        let archive = Archive::open(&path).unwrap();
        let want = &zipit_testkit::small_tree()["notes.txt"];
        assert_eq!(archive.entries().len(), 1);
        assert_eq!(archive.total_size(), want.len() as u64);
        let dest = dir.path().join(path.file_name().unwrap());
        extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        assert_eq!(listing(&dest), ["notes.txt"], "{}", path.display());
        assert!(fs::read(dest.join("notes.txt")).unwrap() == *want);
    }
}

/// The content of the only file in this archive.
fn unpacked(name: &str, content: &[u8]) -> Result<Vec<u8>, Error> {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join(name), dir.path().join("out"));
    fs::write(&path, content).unwrap();
    let archive = Archive::open(&path)?;
    assert_eq!(archive.entries().len(), 1);
    let report = extract(&archive, &dest, &ExtractOptions::default(), &())?;
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    Ok(fs::read(dest.join(&archive.entries()[0].path)).unwrap())
}

/// Like the Unix program of this name, with codes of up to `most` bits.
fn compress(data: &[u8], most: u32) -> Vec<u8> {
    let mut out = vec![0x1f, 0x9d, 0x80 | most as u8];
    let mut section: Vec<bool> = Vec::new();
    let mut table = std::collections::HashMap::new();
    // How many codes the reader knows, which is always one behind.
    let (mut width, mut known, mut is_first) = (9, 257, true);
    let mut put = |code: u32, clears: bool| {
        let mut section_ends = |section: &mut Vec<bool>, width: u32| {
            section.resize(section.len().next_multiple_of(width as usize * 8), false);
            let byte = |bits: &[bool]| bits.iter().rev().fold(0, |sum, &bit| sum << 1 | bit as u8);
            out.extend(section.chunks(8).map(byte));
            section.clear();
        };
        // The original program goes on to 10 even if 9 are the most.
        if known > (1 << width) - 1 && width < most.max(10) {
            section_ends(&mut section, width);
            width += 1;
        }
        section.extend((0..width).map(|bit| code >> bit & 1 == 1));
        if clears {
            section_ends(&mut section, width);
            (width, known, is_first) = (9, 257, true);
        } else if !std::mem::take(&mut is_first) && known < 1 << most {
            known += 1;
        }
    };
    let (mut next, mut code, mut since) = (257, None, 0);
    for &byte in data {
        let Some(before) = code else {
            code = Some(u32::from(byte));
            continue;
        };
        if let Some(&longer) = table.get(&(before, byte)) {
            code = Some(longer);
            continue;
        }
        put(before, false);
        code = Some(u32::from(byte));
        if next < 1 << most {
            table.insert((before, byte), next);
            next += 1;
        } else {
            since += 1;
        }
        // Now and then it starts anew.
        if since == 1003 {
            put(256, true);
            table.clear();
            (next, since) = (257, 0);
        }
    }
    if let Some(code) = code {
        put(code, false);
    }
    // The last section only has whole bytes.
    let byte = |bits: &[bool]| bits.iter().rev().fold(0, |sum, &bit| sum << 1 | bit as u8);
    let rest: Vec<u8> = section.chunks(8).map(byte).collect();
    out.extend(rest);
    out
}

#[test]
fn unix_compress_with_short_and_long_codes() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = long_text();
    data.truncate(700_000);
    data.extend(noise("compress", 200_000));
    // The next code is used before it is known.
    data.extend(vec![b'a'; 5000]);
    for most in 9..=16 {
        let packed = compress(&data, most);
        let path = dir.path().join(format!("{most}.Z"));
        fs::write(&path, &packed).unwrap();
        let (ok, text) = nanazip("t", &path, "");
        assert!(ok, "{most}: {text}");
        assert!(unpacked("a.Z", &packed).unwrap() == data, "{most}");
    }
    assert_eq!(unpacked("a.Z", &compress(b"", 16)).unwrap(), b"");
    // A code that can't exist yet, and lengths of codes that nobody uses.
    for wrong in [&[0x1f, 0x9d, 0x90, b'a', 0xff, 0xff][..], b"\x1f\x9d\x91aaa", b"\x1f\x9d\x88a"] {
        let result = unpacked("a.Z", wrong);
        assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
    }
}

#[test]
fn several_compressed_files_in_a_row_are_one() {
    let read = |name: &str| fs::read(fixtures("tar").join(name)).unwrap();
    let notes = zipit_testkit::small_tree()["notes.txt"].clone();
    let twice = [&notes[..], &notes].concat();
    let lz4 = read("notes.txt.lz4");
    assert!(unpacked("a.lz4", &[&lz4[..], &lz4].concat()).unwrap() == twice);
    // Notes of other programs are in between.
    let note = b"\x51\x2a\x4d\x18\x05\0\0\0hello";
    assert!(unpacked("a.lz4", &[&lz4[..], note, &lz4, note].concat()).unwrap() == twice);
    let mut lz = lzma_rust2::LzipWriter::new(Vec::new(), lzma_rust2::LzipOptions::with_preset(6));
    std::io::Write::write_all(&mut lz, &notes).unwrap();
    let lz = lz.finish().unwrap();
    assert!(unpacked("a.lz", &[&lz[..], &lz].concat()).unwrap() == twice);
}

#[test]
fn what_follows_a_br_file_is_noticed() {
    let mut br = fs::read(fixtures("tar/notes.txt.br")).unwrap();
    assert!(unpacked("a.br", &br).is_ok());
    br.push(b'x');
    let result = unpacked("a.br", &br);
    assert!(matches!(result, Err(Error::NotAnArchive)), "{result:?}");
}

#[test]
fn a_cut_compressed_file_is_damaged() {
    for name in ["notes.txt.lz4", "notes.txt.br"] {
        let whole = fs::read(fixtures("tar").join(name)).unwrap();
        for cut in [whole.len() / 2, whole.len() - 1] {
            let result = unpacked(name, &whole[..cut]);
            assert!(matches!(result, Err(Error::Damaged(_))), "{name} {cut}: {result:?}");
        }
    }
    // Right after a block, where the next one could begin.
    let mut lz4 = lz4_flex::frame::FrameEncoder::new(Vec::new());
    let data = noise("lz4", 200_000);
    std::io::Write::write_all(&mut lz4, &data).unwrap();
    let lz4 = lz4.finish().unwrap();
    assert!(unpacked("a.lz4", &lz4).unwrap() == data);
    let result = unpacked("a.lz4", &lz4[..lz4.len() - 4]);
    assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
    let result = unpacked("a.lz4", &[&lz4[..], b"rest"].concat());
    assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
}

/// Writes `content` as an archive and extracts it. Returns the files and folders, which
/// end with `/`, and what was left out.
fn extracted(name: &str, content: &[u8]) -> (Pairs, Pairs) {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join(name), dir.path().join("dest"));
    fs::write(&path, content).unwrap();
    let archive = Archive::open(&path).unwrap();
    let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
    let mut names = [name, "dest"];
    names.sort();
    assert_eq!(listing(dir.path()), names);
    let mut items = Vec::new();
    for item in walkdir::WalkDir::new(&dest).min_depth(1).sort_by_file_name() {
        let item = item.unwrap();
        let name = item.path().strip_prefix(&dest).unwrap().to_str().unwrap().replace('\\', "/");
        if item.file_type().is_symlink() {
            items.push((name, format!("-> {}", fs::read_link(item.path()).unwrap().display())));
        } else if item.file_type().is_dir() {
            items.push((name + "/", String::new()));
        } else {
            items.push((name, fs::read_to_string(item.path()).unwrap()));
        }
    }
    let skipped = report.skipped.iter();
    let mut skipped: Vec<_> =
        skipped.map(|s| (s.path.display().to_string(), s.reason.clone())).collect();
    skipped.sort();
    (items, skipped)
}

type Pairs = Vec<(String, String)>;

fn pairs(items: &[(&str, &str)]) -> Pairs {
    items.iter().map(|&(a, b)| (a.to_owned(), b.to_owned())).collect()
}

#[test]
fn names_windows_cannot_have_cost_only_their_own_file() {
    let mut tar = Tar::default();
    for name in ["aux.c", "a:b", "Makefile", "makefile", "ok.txt", r"back\slash"] {
        tar.file(name, name.as_bytes());
    }
    let (files, skipped) = extracted("a.tar", &tar.end());
    assert_eq!(files, pairs(&[("Makefile", "Makefile"), ("ok.txt", "ok.txt")]));
    let want = [
        ("a:b", "the name has characters Windows doesn't allow"),
        ("aux.c", "the name is reserved by Windows"),
        (r"back\slash", "the name has characters Windows doesn't allow"),
        ("makefile", "another item already has this name"),
    ];
    assert_eq!(skipped, pairs(&want));
}

#[test]
fn names_that_start_anywhere_end_up_in_the_folder() {
    let mut tar = Tar::default();
    tar.add("./", b'5', "", b"").file("./a/b", b"1").file("/a/c", b"2").file("a//./d", b"3");
    tar.file("../x", b"4").file("a/../../y", b"5").file("//server/z", b"6");
    let (files, skipped) = extracted("a.tar.gz", &gz(&tar.end()));
    assert_eq!(files, pairs(&[("a/", ""), ("a/b", "1"), ("a/c", "2"), ("a/d", "3")]));
    let why = "the name leads outside the folder";
    assert_eq!(skipped, pairs(&[("../x", why), ("//server/z", why), ("a/../../y", why)]));
}

#[test]
fn of_files_with_the_same_name_the_last_one_counts() {
    let mut tar = Tar::default();
    tar.file("a", b"old").file("b", b"b").add("link", b'1', "a", b"").file("./a", b"new");
    let (files, skipped) = extracted("a.tar", &tar.end());
    // The link was made while the old one was there.
    assert_eq!(files, pairs(&[("a", "new"), ("b", "b"), ("link", "old")]));
    assert_eq!(skipped, []);
}

#[test]
fn links_lead_only_to_places_inside() {
    let mut tar = Tar::default();
    tar.file("sub/a.txt", b"a").add("sub/link", b'2', "a.txt", b"");
    tar.add("folder link", b'2', "sub", b"").add("bad", b'2', "../../secret", b"");
    tar.add("copy", b'1', "sub/a.txt", b"").add("lost", b'1', "nowhere", b"");
    tar.add("pipe", b'6', "", b"");
    let (files, skipped) = extracted("a.tar", &tar.end());
    let link = |name: &'static str, to| {
        // Windows allows links only with developer mode or as administrator.
        let refused = skipped.iter().any(|(path, _)| path == name);
        (!refused).then_some((name, to))
    };
    let mut want = vec![("copy", "a"), ("sub/", ""), ("sub/a.txt", "a")];
    want.extend(link("folder link", "-> sub"));
    want.extend(link("sub/link", "-> a.txt"));
    want.sort();
    assert_eq!(files, pairs(&want));
    let reason = |name| skipped.iter().find(|(path, _)| path == name).map(|(_, why)| why.as_str());
    assert_eq!(reason("bad"), Some("the link points outside the folder"));
    assert_eq!(reason("lost"), Some("the file it is linked to isn't in the archive"));
    assert_eq!(reason("pipe"), Some("Windows doesn't have this type of file"));
}

#[test]
fn long_names_and_exact_dates() {
    let long = format!("{}end.txt", "a folder with a long name/".repeat(12));
    let record = |key: &str, value: &str| {
        let rest = format!(" {key}={value}\n");
        // The length counts its own digits.
        let len = (rest.len()..).find(|len| len.to_string().len() + rest.len() == *len).unwrap();
        format!("{len}{rest}")
    };
    let mut tar = Tar::default();
    tar.add("././@LongLink", b'L', "", format!("{long}\0").as_bytes()).file("cut", b"gnu");
    let pax = record("path", &long.replace("end", "日本")) + &record("mtime", "1000000000.25");
    tar.add("pax", b'x', "", pax.as_bytes()).file("cut", b"pax");
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.tar"), tar.end()).unwrap();
    let archive = Archive::open(&dir.path().join("a.tar")).unwrap();
    let entries: Vec<_> =
        archive.entries().iter().map(|e| (e.path.clone(), e.modified_ns)).collect();
    let dates = (1_614_834_368_000_000_000, 1_000_000_000_250_000_000);
    assert_eq!(entries, [(long.clone(), dates.0), (long.replace("end", "日本"), dates.1)]);
    let dest = dir.path().join("dest");
    assert_eq!(extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap().files, 2);
    assert_eq!(fs::read(dest.join(&long)).unwrap(), b"gnu");
}

/// A tiny file that unpacks to an endless name must not fill the memory.
#[test]
fn a_name_without_end_is_refused() {
    let mut tar = Tar::default();
    tar.add("././@LongLink", b'L', "", &vec![b'a'; 40 << 20]).file("cut", b"");
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.tgz"), gz(&tar.end())).unwrap();
    let result = Archive::open(&dir.path().join("a.tgz"));
    assert!(
        matches!(&result, Err(Error::Damaged(why)) if why.contains("name")),
        "{:?}",
        result.err()
    );
}

#[test]
fn a_cut_tar_gives_what_is_whole() {
    let mut tar = Tar::default();
    tar.file("a", b"whole").file("b", &[b'b'; 5000]);
    let cut = &tar.0[..3000];
    for (name, content) in [("a.tar", cut.to_vec()), ("a.tar.gz", gz(cut))] {
        let (files, skipped) = extracted(name, &content);
        assert_eq!(files, pairs(&[("a", "whole")]));
        let cut = "the archive is cut short or damaged, so files may be missing";
        let mut want = pairs(&[("b", "part of its data is missing"), (name, cut)]);
        want.sort();
        assert_eq!(skipped, want);
    }
}

#[test]
fn reading_the_list_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zeros.gz");
    fs::write(&path, gz(&vec![0; 200 << 20])).unwrap();
    let start = std::time::Instant::now();
    let result = Archive::open_with(&path, None, &CancelSoon::default());
    assert!(matches!(result, Err(Error::Cancelled)), "{:?}", result.err());
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[test]
fn what_follows_a_gz_file_is_ignored() {
    let twice = [gz(b"one "), gz(b"two"), vec![0; 700]].concat();
    let (files, skipped) = extracted("a.txt.gz", &twice);
    assert_eq!((files, skipped), (pairs(&[("a.txt", "one two")]), vec![]));
}

#[test]
fn zip_files_of_other_programs() {
    let open = |name: &str| !name.contains("explorer") && !name.contains("password");
    // Without an exact time, the date is one of every 2 seconds.
    check_all(samples("zip", open), None, Duration::from_secs(2));
    let locked = |name: &str| name.contains("-password-");
    check_all(samples("zip", locked), Some("correct horse"), Duration::from_secs(2));
}

#[test]
fn a_password_in_another_encoding() {
    // The bytes of the password as old programs, newer ones and the newest would use it.
    let script = "[Console]::OutputEncoding, [Text.Encoding]::Default, [Text.Encoding]::UTF8 \
                  | % { [BitConverter]::ToString($_.GetBytes('gr' + [char]252 + [char]223 + 'e')) }";
    let output = Command::new("powershell").args(["-NoProfile", "-Command", script]).output();
    let output = String::from_utf8(output.unwrap().stdout).unwrap();
    let bytes = |line: &str| -> Vec<u8> {
        line.split('-').map(|byte| u8::from_str_radix(byte, 16).unwrap()).collect()
    };
    let encodings: Vec<_> = output.lines().map(bytes).collect();
    assert_eq!((encodings.len(), encodings[2].len()), (3, 7), "{output}");
    let dir = tempfile::tempdir().unwrap();
    for password in encodings {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .with_aes_encryption_bytes(zip::AesMode::Aes256, &password);
        zip.start_file("a.txt", options).unwrap();
        std::io::Write::write_all(&mut zip, b"open").unwrap();
        let path = dir.path().join("a.zip");
        fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        let archive = Archive::open(&path).unwrap();
        archive.unlock(&Password::new("grüße".into())).unwrap();
        assert_eq!(test_archive(&archive, &()).unwrap(), []);
        let wrong = Password::new("grüsse".into());
        assert!(matches!(archive.unlock(&wrong), Err(Error::WrongPassword)));
    }
}

/// It has no entries for folders, and the old encoding of this PC for names.
#[test]
fn the_zip_of_explorer() {
    let dir = tempfile::tempdir().unwrap();
    let archive = Archive::open(&fixtures("zip").join("explorer.zip")).unwrap();
    let report = extract(&archive, dir.path(), &ExtractOptions::default(), &()).unwrap();
    assert_eq!((report.files, report.skipped.len()), (4, 0));
    for (name, data) in zipit_testkit::small_tree() {
        if !name.ends_with('/') && !name.starts_with('日') {
            let path = dir.path().join(&name);
            assert!(fs::read(&path).unwrap() == data, "{name}");
            let date = fs::metadata(&path).unwrap().modified().unwrap();
            let date = date.duration_since(std::time::SystemTime::UNIX_EPOCH).unwrap();
            // A .zip has the time on the clock where it was made, which may be another time zone.
            let off = date.abs_diff(zipit_testkit::SMALL_TREE_DATE).as_secs();
            let from_quarter = (off % 900).min(900 - off % 900);
            assert!(off <= 14 * 3600 && from_quarter <= 2, "{date:?}");
        }
    }
}

#[test]
fn a_locked_zip_needs_the_right_password() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["nanazip-password-classic.zip", "nanazip-password-aes.zip"] {
        let archive = Archive::open(&fixtures("zip").join(name)).unwrap();
        assert!(archive.locked());
        let options = ExtractOptions::default();
        let result = extract(&archive, dir.path(), &options, &());
        assert!(matches!(result, Err(Error::PasswordNeeded)));
        assert!(matches!(test_archive(&archive, &()), Err(Error::PasswordNeeded)));
        // The classic check lets one in 256 wrong ones pass.
        for n in 0..if name.contains("aes") { 20 } else { 1500 } {
            let result = archive.unlock(&Password::new(format!("wrong {n}")));
            assert!(matches!(result, Err(Error::WrongPassword)), "{name} {n} {result:?}");
        }
        assert!(archive.locked());
        assert_eq!(listing(dir.path()), [""; 0]);
        archive.unlock(&Password::new("correct horse".into())).unwrap();
        assert!(!archive.locked());
        assert_eq!(test_archive(&archive, &()).unwrap(), []);
    }
}

#[test]
fn a_file_with_another_password_replaces_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixtures("zip").join("nanazip-two-passwords.zip");
    for (password, opened, other) in
        [("one", "日本語.txt", "notes.txt"), ("two", "notes.txt", "日本語.txt")]
    {
        fs::write(dir.path().join(other), "old").unwrap();
        let archive =
            Archive::open_with(&path, Some(&Password::new(password.into())), &()).unwrap();
        let options =
            ExtractOptions { existing: zipit_core::Existing::Overwrite, ..Default::default() };
        let report = extract(&archive, dir.path(), &options, &()).unwrap();
        assert_eq!(report.files, 1, "{password}");
        assert_eq!(report.skipped[0].path, Path::new(other));
        assert_eq!(report.skipped[0].reason, "it has a different password");
        assert_eq!(fs::read(dir.path().join(other)).unwrap(), b"old");
        assert!(dir.path().join(opened).metadata().unwrap().modified().is_ok());
        assert_eq!(listing(dir.path()), ["notes.txt", "日本語.txt"]);
    }
}

#[test]
fn zip_names_in_every_encoding() {
    let unicode = |header: &[u8], name: &str| {
        let mut crc = flate2::Crc::new();
        crc.update(header);
        let content = [&[1], &crc.sum().to_le_bytes()[..], name.as_bytes()].concat();
        [&[0x75, 0x70], &(content.len() as u16).to_le_bytes()[..], &content].concat()
    };
    let extra = unicode(b"wrong.txt", "right ü.txt");
    let outdated = unicode(b"another.txt", "renamed.txt");
    let mut zip = Zip::default();
    let file = ZipFile { data: b"x", ..Default::default() };
    zip.add(&ZipFile { name: "utf8 ü日.txt".as_bytes(), flags: 0x800, ..file });
    zip.add(&ZipFile { name: "unmarked ü日.txt".as_bytes(), ..file });
    zip.add(&ZipFile { name: b"wrong.txt", extra: &extra, ..file });
    zip.add(&ZipFile { name: b"kept.txt", extra: &outdated, ..file });
    zip.add(&ZipFile { name: b"folder\\sub\\file.txt", ..file });
    zip.add(&ZipFile { name: b"empty folder\\", data: b"", ..file });
    zip.add(&ZipFile { name: b"old folder", data: b"", attributes: 0x10, ..file });
    zip.add(&ZipFile { name: b"..\\out.txt", ..file });
    zip.add(&ZipFile { name: b"C:\\out.txt", ..file });
    let (files, skipped) = extracted("a.zip", &zip.end(0));
    let mut want = vec![("empty folder/", ""), ("folder/", ""), ("folder/sub/", "")];
    want.extend(["folder/sub/file.txt", "kept.txt"].map(|name| (name, "x")));
    want.push(("old folder/", ""));
    want.extend(["right ü.txt", "unmarked ü日.txt", "utf8 ü日.txt"].map(|name| (name, "x")));
    assert_eq!(files, pairs(&want));
    let paths: Vec<_> = skipped.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["../out.txt", "C:/out.txt"]);
}

/// Asks Windows, by way of PowerShell, when this was here.
fn local_time(text: &str) -> i64 {
    let script = format!("([datetime]'{text}').ToUniversalTime().ToFileTimeUtc()");
    let output = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output();
    let time: i64 = String::from_utf8(output.unwrap().stdout).unwrap().trim().parse().unwrap();
    (time - 116_444_736_000_000_000) * 100
}

#[test]
fn zip_dates_are_local_unless_there_is_an_exact_one() {
    let dos = |month: u16| (41 << 9 | month << 5 | 15, 12 << 11 | 30 << 5 | 7);
    let unix = [&b"UT\x05\0\x01"[..], &1_000_000_000u32.to_le_bytes()].concat();
    let ntfs_time = 116_444_736_000_000_000u64 + 10_000_000_001_234_567;
    let ntfs = [&b"\x0a\0\x20\0\0\0\0\0\x01\0\x18\0"[..], &ntfs_time.to_le_bytes(), &[1; 16]];
    let both = [&unix[..], &ntfs.concat()].concat();
    let mut zip = Zip::default();
    let file = ZipFile::default();
    zip.add(&ZipFile { name: b"january", date: dos(1), ..file });
    zip.add(&ZipFile { name: b"july", date: dos(7), ..file });
    zip.add(&ZipFile { name: b"unix", extra: &unix, ..file });
    zip.add(&ZipFile { name: b"ntfs", extra: &both, ..file });
    zip.add(&ZipFile { name: b"none", date: (0, 0), ..file });
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.zip"), zip.end(0)).unwrap();
    let archive = Archive::open(&dir.path().join("a.zip")).unwrap();
    let dates: Vec<_> = archive.entries().iter().map(|e| e.modified_ns).collect();
    let second = 1_000_000_000;
    let want = [
        local_time("2021-01-15T12:30:14"),
        local_time("2021-07-15T12:30:14"),
        second * second,
        second * second + 123_456_700,
        zipit_core::NO_DATE,
    ];
    assert_eq!(dates, want);
}

#[test]
fn a_download_marks_what_comes_out_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zip");
    fs::write(&path, Zip::default().add(&ZipFile { name: b"a.exe", ..Default::default() }).end(0))
        .unwrap();
    let mark = "[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(dir.path().join("a.zip:Zone.Identifier"), mark).unwrap();
    let archive = Archive::open(&path).unwrap();
    extract(&archive, &dir.path().join("out"), &ExtractOptions::default(), &()).unwrap();
    assert_eq!(fs::read_to_string(dir.path().join("out/a.exe:Zone.Identifier")).unwrap(), mark);
}

#[test]
fn many_files_are_read_at_once() {
    let name = |i: usize| format!("folder {}/file {i}.txt", i % 70);
    let data = |i: usize| format!("{i} ").repeat(i % 900);
    let mut zip = Zip::default();
    for i in 0..5000 {
        let (name, data) = (name(i), data(i));
        let (name, data) = (name.as_bytes(), data.as_bytes());
        zip.add(&ZipFile { name, data, method: 8, ..Default::default() });
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zip");
    fs::write(&path, zip.end(0)).unwrap();
    let archive = Archive::open(&path).unwrap();
    for threads in [1, 8] {
        let dest = dir.path().join(threads.to_string());
        let options = ExtractOptions { threads, ..Default::default() };
        let report = extract(&archive, &dest, &options, &()).unwrap();
        assert_eq!((report.files, report.skipped.len()), (5000, 0));
        for i in 0..5000 {
            assert!(fs::read_to_string(dest.join(name(i))).unwrap() == data(i), "{i}");
        }
    }
}

#[test]
fn only_what_a_zip_declares_is_written() {
    let mut zip = Zip::default();
    let big = vec![b'0'; 10 << 20];
    let mut crc = flate2::Crc::new();
    crc.update(&big[..10]);
    let crc = Some(crc.sum());
    zip.add(&ZipFile { name: b"small", data: b"small", ..Default::default() });
    zip.list(&ZipFile { name: b"same", data: b"small", ..Default::default() }, 5, 0);
    zip.add(&ZipFile {
        name: b"bomb",
        data: &big,
        method: 8,
        size: Some(10),
        crc,
        ..Default::default()
    });
    zip.add(&ZipFile { name: b"short", data: b"abc", size: Some(9), ..Default::default() });
    zip.add(&ZipFile { name: b"bad sum", data: b"abc", crc: Some(1), ..Default::default() });
    zip.add(&ZipFile { name: b"odd", data: b"abc", method: 77, ..Default::default() });
    zip.list(&ZipFile { name: b"nowhere", ..Default::default() }, 5, 1 << 30);
    let (files, skipped) = extracted("a.zip", &zip.end(0));
    assert_eq!(files, pairs(&[("same", "small"), ("small", "small")]));
    let paths: Vec<_> = skipped.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["bad sum", "bomb", "nowhere", "odd", "short"], "{skipped:?}");
    assert_eq!(skipped[3].1, "it is compressed in a way zipit can't read (method 77)");
}

#[test]
fn links_in_a_zip() {
    let mut zip = Zip::default();
    let unix = |mode: u32| (3, mode << 16);
    let file = ZipFile { system: 3, ..Default::default() };
    zip.add(&ZipFile { name: b"a.txt", data: b"a", ..file });
    let (system, attributes) = unix(0o120777);
    zip.add(&ZipFile { name: b"link", data: b"a.txt", system, attributes, ..file });
    zip.add(&ZipFile { name: b"bad", data: b"../../a.txt", system, attributes, ..file });
    let (system, attributes) = unix(0o010644);
    zip.add(&ZipFile { name: b"pipe", system, attributes, ..file });
    let (files, skipped) = extracted("a.zip", &zip.end(0));
    let reason = |name| skipped.iter().find(|(path, _)| path == name).map(|(_, why)| why.as_str());
    match reason("link") {
        None => assert_eq!(files, pairs(&[("a.txt", "a"), ("link", "-> a.txt")])),
        Some(_) => assert_eq!(files, pairs(&[("a.txt", "a")])),
    }
    assert_eq!(reason("bad"), Some("the link points outside the folder"));
    assert_eq!(reason("pipe"), Some("Windows doesn't have this type of file"));
}

#[test]
fn a_zip_that_is_not_whole_says_why() {
    let mut zip = Zip::default();
    zip.add(&ZipFile { name: b"a", data: b"a", ..Default::default() });
    let dir = tempfile::tempdir().unwrap();
    let error = |name: &str, content: &[u8]| {
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        Archive::open(&path).err().unwrap().to_string()
    };
    let split = "zipit can't open archives that are split this way";
    assert_eq!(error("a.zip", &zip.end(1)), split);
    assert_eq!(error("a.z01", &[b"PK\x07\x08", &zip.files[..]].concat()), split);
    let whole = zip.end(0);
    let cut = &whole[..whole.len() - 30];
    let text = error("cut.zip", cut);
    assert!(text.contains("the end is missing"), "{text}");
    let text = error("cut.zip.001", cut);
    assert!(text.ends_with("cut.zip.002 is missing, which is a part of this archive"), "{text}");
}

#[test]
fn seven_zip_files_of_other_programs() {
    let open = |name: &str| name.starts_with("nanazip-") && !name.contains("password");
    check_all(samples("7z", open), None, Duration::from_micros(1));
    let locked = |name: &str| name.contains("password");
    check_all(samples("7z", locked), Some("correct horse"), Duration::from_micros(1));
}

/// Like a program: the same place called from everywhere, and tables of numbers.
fn program() -> Vec<u8> {
    let noise = zipit_testkit::noise("program", 4000);
    let mut data = b"MZ".to_vec();
    for i in 0..4000u32 {
        data.push(0xe8);
        data.extend((0x20_0000u32.wrapping_sub(i * 6)).to_le_bytes());
        data.push(noise[i as usize]);
    }
    data
}

/// Over a megabyte for each of several threads.
fn long_text() -> Vec<u8> {
    let line = |n: u32| format!("line {} of something long\n", n * 7919 % 4096);
    (0..240_000).map(line).collect::<String>().into_bytes()
}

#[test]
fn seven_zip_files_with_filters_and_chunks() {
    let dir = tempfile::tempdir().unwrap();
    for (starts, name, data) in
        [("program-", "program.exe", program()), ("long-", "long.txt", long_text())]
    {
        for path in samples("7z", |name| name.starts_with(starts)) {
            let archive = Archive::open(&path).unwrap();
            for threads in [1, 8] {
                let options = ExtractOptions {
                    threads,
                    existing: zipit_core::Existing::Overwrite,
                    ..Default::default()
                };
                let report = extract(&archive, dir.path(), &options, &()).unwrap();
                assert_eq!(report.skipped, [], "{}", path.display());
                assert!(fs::read(dir.path().join(name)).unwrap() == data, "{}", path.display());
            }
        }
    }
}

#[test]
fn a_locked_seven_zip_needs_the_right_password() {
    let (right, wrong) = ("correct horse", "correct mouse");
    let (right, wrong) = (Password::new(right.into()), Password::new(wrong.into()));
    let hidden = fixtures("7z").join("nanazip-password-hidden.7z");
    assert!(matches!(Archive::open(&hidden), Err(Error::PasswordNeeded)));
    let result = Archive::open_with(&hidden, Some(&wrong), &());
    assert!(matches!(result, Err(Error::WrongPassword)), "{:?}", result.err());
    assert!(!Archive::open_with(&hidden, Some(&right), &()).unwrap().locked());
    for name in ["nanazip-password-solid.7z", "nanazip-password-stored.7z"] {
        let archive = Archive::open(&fixtures("7z").join(name)).unwrap();
        assert!(archive.locked(), "{name}");
        assert!(matches!(archive.unlock(&wrong), Err(Error::WrongPassword)), "{name}");
        assert!(archive.locked(), "{name}");
        archive.unlock(&right).unwrap();
        assert!(!archive.locked(), "{name}");
    }
}

#[test]
fn a_damaged_block_costs_only_its_own_files() {
    let whole = fs::read(fixtures("7z").join("nanazip-not-solid.7z")).unwrap();
    let mut damaged = whole.clone();
    damaged[32 + 20] ^= 1;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.7z");
    fs::write(&path, damaged).unwrap();
    let archive = Archive::open(&path).unwrap();
    let report = extract(&archive, &dir.path().join("out"), &Default::default(), &()).unwrap();
    assert_eq!((report.files, report.skipped.len()), (4, 1), "{:?}", report.skipped);
    assert!(report.skipped[0].reason.starts_with("it is damaged"), "{:?}", report.skipped);
}

#[test]
fn a_missing_part_of_a_seven_zip_is_named() {
    let dir = tempfile::tempdir().unwrap();
    for part in ["nanazip-parts.7z.001", "nanazip-parts.7z.002"] {
        fs::copy(fixtures("7z").join(part), dir.path().join(part)).unwrap();
    }
    let result = Archive::open(&dir.path().join("nanazip-parts.7z.002"));
    let missing = dir.path().join("nanazip-parts.7z.003");
    assert!(
        matches!(&result, Err(Error::MissingPart(path)) if *path == missing),
        "{:?}",
        result.err()
    );
    let cut = dir.path().join("cut.7z");
    fs::copy(fixtures("7z").join("nanazip-parts.7z.001"), &cut).unwrap();
    let text = Archive::open(&cut).err().unwrap().to_string();
    assert!(text.contains("the end is missing"), "{text}");
}

const DEFLATE: &[u8] = &[4, 1, 8];
const LZMA2: &[u8] = &[0x21];
const COPY: &[u8] = &[0];

fn deflated(data: &[u8]) -> Vec<u8> {
    let mut packed = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut packed, data).unwrap();
    packed.finish().unwrap()
}

#[test]
fn seven_zip_items_without_data() {
    let archive = SevenZip {
        method: (COPY, &[]),
        packed: b"abc",
        files: &[("a.txt", 1), (r"old\b.txt", 2)],
        empty: &[("nothing", false), ("deleted", true)],
    };
    let (files, skipped) = extracted("a.7z", &archive.bytes());
    let want = [("a.txt", "a"), ("nothing", ""), ("old/", ""), ("old/b.txt", "bc")];
    assert_eq!((files, skipped), (pairs(&want), vec![]));
}

/// Extracting must take long enough to be cancelled in the middle.
fn check_cancelling(archive: &Archive, dest: &Path, options: &ExtractOptions) {
    let options = ExtractOptions { existing: zipit_core::Existing::Overwrite, ..options.clone() };
    let attempt = || {
        let start = Instant::now();
        assert_eq!(extract(archive, dest, &options, &()).unwrap().files, 1);
        let needed = start.elapsed();
        let start = Instant::now();
        let result = extract(archive, dest, &options, &CancelAt(start + needed / 8));
        let is_quick = start.elapsed() < needed / 2;
        let text = format!("{result:?} after {:?} of {needed:?}", start.elapsed());
        if is_quick && matches!(result, Err(Error::Cancelled)) { Ok(()) } else { Err(text) }
    };
    // The computer may have been busy with something else during one of them, but hardly always.
    let result = attempt().or_else(|_| attempt()).or_else(|_| attempt());
    assert_eq!(result, Ok(()));
}

#[test]
fn one_file_from_the_end_of_a_block() {
    let zeros = 200 << 20;
    let packed = deflated(&[&vec![0; zeros][..], b"last"].concat());
    let archive = SevenZip {
        method: (DEFLATE, &[]),
        packed: &packed,
        files: &[("zeros", zeros as u64), ("last.txt", 4)],
        empty: &[],
    };
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join("a.7z"), dir.path().join("out"));
    fs::write(&path, archive.bytes()).unwrap();
    let archive = Archive::open(&path).unwrap();
    let options = ExtractOptions { only: vec!["last.txt".into()], ..Default::default() };
    check_cancelling(&archive, &dest, &options);
    assert_eq!(listing(&dest), ["last.txt"]);
    assert_eq!(fs::read(dest.join("last.txt")).unwrap(), b"last");
}

#[test]
fn a_block_that_needs_too_much_memory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.7z");
    let archive = SevenZip {
        method: (LZMA2, &[39]), // a dictionary of 3 GB
        packed: &[0],
        files: &[("huge", 5 << 30)],
        empty: &[("small", false)],
    };
    fs::write(&path, archive.bytes()).unwrap();
    let archive = Archive::open(&path).unwrap();
    let options =
        ExtractOptions { memory_limit: 1 << 30, only: vec!["huge".into()], ..Default::default() };
    // Free space is checked first, so this may stop there on a full drive.
    match extract(&archive, &dir.path().join("out"), &options, &()) {
        Ok(report) => {
            let reason = "it needs more memory than this PC can spare";
            assert_eq!(report.skipped[0].reason, reason);
        }
        Err(e) => assert!(matches!(e, Error::NotEnoughSpace { .. }), "{e:?}"),
    }
}

/// What is in an archive once it is extracted, in the form of `rar/expected.txt`.
fn contents(archive: &Archive) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(test_archive(archive, &()).unwrap(), []);
    let report = extract(archive, dir.path(), &ExtractOptions::default(), &()).unwrap();
    let describe = |entry: &zipit_core::format::Entry| {
        let name = &entry.path;
        let path = dir.path().join(name);
        if let EntryKind::Link { target, .. } = &entry.kind {
            return format!("link {target} {name}");
        }
        assert!(report.skipped.iter().all(|skipped| skipped.path != Path::new(name)), "{report:?}");
        if path.is_dir() {
            return format!("dir {name}");
        }
        let mut crc = flate2::Crc::new();
        crc.update(&fs::read(path).unwrap());
        format!("{:08x} {} {name}", crc.sum(), crc.amount())
    };
    let mut contents: Vec<_> = archive.entries().iter().map(describe).collect();
    contents.sort();
    contents
}

fn open_with(path: &Path, password: &str) -> Result<Archive, Error> {
    let password = (!password.is_empty()).then(|| Password::new(password.to_owned()));
    Archive::open_with(path, password.as_ref(), &())
}

#[test]
fn rar_files_of_other_programs() {
    let expected = fs::read_to_string(fixtures("rar").join("expected.txt")).unwrap();
    for sample in expected.replace('\r', "").split("\n\n") {
        let mut lines = sample.lines();
        let name = lines.next().unwrap();
        let (name, password) = name.split_once(' ').unwrap_or((name, ""));
        let archive = open_with(&fixtures("rar").join(name), password).unwrap();
        assert_eq!(contents(&archive), lines.collect::<Vec<_>>(), "{name}");
        assert!(archive.left_out().is_empty(), "{name}");
    }
}

#[test]
fn rar_dates_and_attributes() {
    let entries = |name| Archive::open(&fixtures("rar").join(name)).unwrap().entries().to_vec();
    let date = |name, path| {
        let entry = entries(name).into_iter().find(|entry| entry.path == path);
        entry.unwrap().modified_ns
    };
    // Old ones store the time on the clock.
    assert_eq!(date("rar.rar", "test.txt"), local_time("2011-06-26T14:53:46"));
    assert_eq!(date("rar5_win32.rar", "test.bin") / 1_000_000, 1_538_456_715_410);
    assert_eq!(date("rar5_win32.rar", "testdir") / 1_000_000, 1_556_872_382_089);
    let marks: Vec<_> = entries("rar5_fileattr.rar")
        .into_iter()
        .filter(|entry| !matches!(entry.kind, EntryKind::Dir))
        .map(|entry| (entry.path, entry.readonly, entry.hidden))
        .collect();
    let want = [
        ("readonly.txt", true, false),
        ("hidden.txt", false, true),
        ("system.txt", false, false),
        ("ro_hidden.txt", true, true),
    ];
    assert_eq!(marks, want.map(|(name, readonly, hidden)| (name.to_owned(), readonly, hidden)));
}

#[test]
fn a_locked_rar_needs_the_right_password() {
    for name in ["rar4_encrypted_filenames", "rar4_solid_encrypted_filenames"]
        .into_iter()
        .chain(["rar5_encrypted_filenames", "rar5_solid_encrypted_filenames"])
    {
        let path = fixtures("rar").join(format!("{name}.rar"));
        assert!(matches!(open_with(&path, ""), Err(Error::PasswordNeeded)), "{name}");
        let result = open_with(&path, "wrong");
        assert!(matches!(result, Err(Error::WrongPassword)), "{name}: {:?}", result.err());
        assert!(!open_with(&path, "password").unwrap().locked(), "{name}");
    }
    for name in ["rar4_encrypted", "rar4_solid_encrypted", "rar5_encrypted", "rar5_solid_encrypted"]
    {
        let archive = Archive::open(&fixtures("rar").join(format!("{name}.rar"))).unwrap();
        assert!(archive.locked(), "{name}");
        assert!(matches!(test_archive(&archive, &()), Err(Error::PasswordNeeded)), "{name}");
        for wrong in ["wrong", "Password", "", "correct horse battery staple"] {
            let result = archive.unlock(&Password::new(wrong.into()));
            assert!(matches!(result, Err(Error::WrongPassword)), "{name} {wrong} {result:?}");
        }
        assert!(archive.locked(), "{name}");
        archive.unlock(&Password::new("password".into())).unwrap();
        assert!(!archive.locked(), "{name}");
    }
}

#[test]
fn a_rar_with_two_passwords() {
    for name in ["rar4_encrypted.rar", "rar5_encrypted.rar"] {
        for (password, other) in [("password", "d.txt"), ("password2", "b.txt")] {
            let archive = open_with(&fixtures("rar").join(name), password).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let report = extract(&archive, dir.path(), &Default::default(), &()).unwrap();
            assert_eq!((report.files, report.skipped.len()), (3, 1), "{name} {password}");
            assert_eq!(report.skipped[0].path, Path::new(other), "{name}");
            let reason = &report.skipped[0].reason;
            assert!(reason.ends_with("a different password"), "{name}: {reason}");
        }
    }
}

const PARTS: [&str; 4] = ["a.part1.rar", "a.part2.rar", "a.part3.rar", "a.part4.rar"];
const OLD_PARTS: [&str; 4] = ["a.rar", "a.r00", "a.r01", "a.r02"];

fn rar(version: ArchiveVersion, files: &[(&str, Vec<u8>)]) -> Builder {
    let mut rar = Builder::new(version);
    for (name, data) in files {
        rar.add_bytes(name.as_bytes().to_vec(), data.clone(), None, None).unwrap();
    }
    rar
}

#[test]
fn a_split_rar_opens_from_any_part() {
    let files = ["one", "two", "three"].map(|name| (name, zipit_testkit::noise(name, 45_000)));
    for (version, names) in [(ArchiveVersion::Rar50, PARTS), (ArchiveVersion::Rar40, OLD_PARTS)] {
        for solid in [false, true] {
            let rar = rar(version, &files).solid(solid).volume_size(Some(40_000));
            let parts = rar.password(Some(b"secret".to_vec())).build_volumes(None).unwrap();
            assert_eq!(parts.len(), names.len());
            let dir = tempfile::tempdir().unwrap();
            let file = |name: &str| dir.path().join(name);
            for (name, part) in names.iter().zip(&parts) {
                fs::write(file(name), part).unwrap();
            }
            for opened in names {
                let archive = open_with(&file(opened), "secret").unwrap();
                let out = tempfile::tempdir().unwrap();
                let report = extract(&archive, out.path(), &Default::default(), &()).unwrap();
                assert_eq!((report.files, report.skipped), (3, vec![]), "{opened}");
                for (name, data) in &files {
                    assert!(fs::read(out.path().join(name)).unwrap() == *data, "{name}");
                }
            }
            for (missing, part) in names.iter().zip(&parts) {
                fs::remove_file(file(missing)).unwrap();
                for opened in names.iter().filter(|name| *name != missing) {
                    let result = open_with(&file(opened), "secret");
                    let is_named =
                        matches!(&result, Err(Error::MissingPart(path)) if *path == file(missing));
                    assert!(is_named, "{opened} without {missing}: {:?}", result.err());
                }
                fs::write(file(missing), part).unwrap();
            }
        }
    }
}

#[test]
fn names_that_only_look_like_parts_of_a_rar() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name| dir.path().join(name);
    let sample = |name| fs::read(fixtures("rar").join(name)).unwrap();
    let (solid, other) = (sample("rar5_multiple_files_solid.rar"), sample("rar5_blake2.rar"));
    fs::write(file("book.part2.rar"), &solid).unwrap();
    assert_eq!(Archive::open(&file("book.part2.rar")).unwrap().entries().len(), 4);
    fs::write(file("book.part1.rar"), &other).unwrap();
    assert_eq!(Archive::open(&file("book.part2.rar")).unwrap().entries().len(), 4);
    // Cut by a program that knows nothing about archives.
    fs::write(file("cut.rar.001"), &solid[..300]).unwrap();
    fs::write(file("cut.rar.002"), &solid[300..]).unwrap();
    let archive = Archive::open(&file("cut.rar.002")).unwrap();
    assert_eq!(contents(&archive).len(), 4);
}

#[test]
fn many_files_of_a_rar_are_read_at_once() {
    let names: Vec<_> = (0..300).map(|n| format!("folder {}/{n}.txt", n % 7)).collect();
    let data = |n: usize| format!("{n} ").repeat(1 + n * n % 9000).into_bytes();
    let files: Vec<_> = names.iter().enumerate().map(|(n, name)| (&**name, data(n))).collect();
    let dir = tempfile::tempdir().unwrap();
    for version in [ArchiveVersion::Rar50, ArchiveVersion::Rar40] {
        let path = dir.path().join("a.rar");
        fs::write(&path, rar(version, &files).to_bytes().unwrap()).unwrap();
        let archive = Archive::open(&path).unwrap();
        let out = tempfile::tempdir().unwrap();
        let report = extract(&archive, out.path(), &Default::default(), &()).unwrap();
        assert_eq!((report.files, report.skipped), (300, vec![]));
        for (name, data) in &files {
            assert!(fs::read(out.path().join(name)).unwrap() == *data, "{name}");
        }
        let out = tempfile::tempdir().unwrap();
        let options = ExtractOptions { only: vec!["folder 3".into()], ..Default::default() };
        let report = extract(&archive, out.path(), &options, &()).unwrap();
        assert_eq!(
            report.files,
            names.iter().filter(|name| name.starts_with("folder 3")).count() as u64
        );
    }
}

#[test]
fn one_file_from_the_end_of_a_solid_rar() {
    let letters = zipit_testkit::noise("letters", 4 << 20).into_iter().map(|n| b'a' + n % 16);
    let files = [("letters", letters.collect()), ("last.txt", b"last".to_vec())];
    let method = rars::rar15_40::Rar29Method::Ppmd; // the slowest to read
    let rar = rar(ArchiveVersion::Rar40, &files).solid(true).compression_method(Some(method));
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join("a.rar"), dir.path().join("out"));
    fs::write(&path, rar.to_bytes().unwrap()).unwrap();
    let archive = Archive::open(&path).unwrap();
    let options = ExtractOptions { only: vec!["last.txt".into()], ..Default::default() };
    check_cancelling(&archive, &dest, &options);
    assert_eq!(listing(&dest), ["last.txt"]);
    assert_eq!(fs::read(dest.join("last.txt")).unwrap(), b"last");
}

#[test]
fn a_copy_without_its_original() {
    let archive = Archive::open(&fixtures("rar").join("rar5_hardlink.rar")).unwrap();
    let options = ExtractOptions { only: vec!["hardlink.txt".into()], ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(extract(&archive, dir.path(), &options, &()).unwrap().files, 1);
    assert_eq!(listing(dir.path()), ["hardlink.txt"]);
    assert_eq!(fs::read(dir.path().join("hardlink.txt")).unwrap().len(), 5);
}

#[test]
fn a_damaged_file_in_a_rar_costs_only_itself() {
    let files = ["one", "two", "three"].map(|name| (name, zipit_testkit::noise(name, 3000)));
    for version in [ArchiveVersion::Rar50, ArchiveVersion::Rar40] {
        let mut bytes = rar(version, &files).store(true).to_bytes().unwrap();
        let at = bytes.windows(20).position(|part| part == &files[1].1[..20]).unwrap();
        bytes[at + 1000] ^= 1;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.rar"), bytes).unwrap();
        let archive = Archive::open(&dir.path().join("a.rar")).unwrap();
        let report = extract(&archive, &dir.path().join("out"), &Default::default(), &()).unwrap();
        assert_eq!((report.files, report.skipped.len()), (2, 1));
        assert_eq!(report.skipped[0].path, Path::new("two"));
        let reason = &report.skipped[0].reason;
        assert!(reason.starts_with("it is damaged"), "{reason}");
        assert_eq!(listing(&dir.path().join("out")), ["one", "three"]);
    }
}

#[test]
fn a_rar_that_needs_too_much_memory_is_refused() {
    let files = [("a.bin", zipit_testkit::noise("a", 5000).repeat(3))];
    let rar = rar(ArchiveVersion::Rar50, &files).dictionary_size(Some(1 << 30));
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.rar"), rar.to_bytes().unwrap()).unwrap();
    let archive = Archive::open(&dir.path().join("a.rar")).unwrap();
    for (memory_limit, extracted) in [(512 << 20, 0), (2 << 30, 1)] {
        let options = ExtractOptions { memory_limit, ..Default::default() };
        let report = extract(&archive, &dir.path().join("out"), &options, &()).unwrap();
        assert_eq!(report.files, extracted);
        if extracted == 0 {
            let reason = "it needs more memory than this PC can spare";
            assert_eq!(report.skipped[0].reason, reason);
        }
    }
}

/// Makes the samples again. Needs NanaZip's `7z` and Windows' own `tar`.
#[test]
#[ignore = "changes the samples"]
fn make_samples() {
    let dir = tempfile::tempdir().unwrap();
    write_small_tree(dir.path());
    // Only those with this in their name.
    let only = std::env::var("ZIPIT_SAMPLES").unwrap_or_default();
    let run = |program: &str, folder: &str, name: &str, options: &str| {
        if !name.contains(&only) {
            return;
        }
        let out = fixtures(folder).join(name);
        if !options.starts_with("d ") && !options.ends_with("-ptwo") {
            for old in listing(&fixtures(folder)).iter().filter(|old| old.starts_with(name)) {
                fs::remove_file(fixtures(folder).join(old)).unwrap();
            }
        }
        let mut command = Command::new(program);
        for option in options.split(' ') {
            match option {
                "OUT" => command.arg(&out),
                "ALL" => command.args(listing(dir.path())),
                option => command.arg(option.replace('\u{a0}', " ")),
            };
        }
        let output = command.current_dir(dir.path()).output().unwrap();
        assert!(output.status.success(), "{name}: {}", String::from_utf8_lossy(&output.stdout));
    };
    let nanazip = |folder, name, options| run("7z", folder, name, options);
    let windows = |folder, name, options| {
        run(r"C:\Windows\System32\tar.exe", folder, name, options);
    };
    nanazip("tar", "nanazip.tar", "a -ttar OUT ALL");
    windows("tar", "windows.tar", "-cf OUT ALL");
    windows(
        "tar",
        "windows-old.tar",
        "--format=gnutar --options gnutar:hdrcharset=UTF-8 -cf OUT ALL",
    );
    windows("tar", "windows.tar.gz", "-czf OUT ALL");
    windows("tar", "windows.tar.bz2", "-cjf OUT ALL");
    windows("tar", "windows.tar.xz", "-cJf OUT ALL");
    windows("tar", "windows.tar.zst", "--zstd -cf OUT ALL");
    windows("tar", "windows.tar.lz", "--lzip -cf OUT ALL");
    windows("tar", "windows.tar.Z", "--compress -cf OUT ALL");
    for (name, method) in [
        ("deflate", "Deflate"),
        ("deflate64", "Deflate64"),
        ("bzip2", "BZip2"),
        ("lzma", "LZMA"),
        ("ppmd", "PPMd"),
        ("zstd", "zstd"),
        ("xz", "xz"),
        ("stored", "Copy"),
        ("password-classic", "Deflate -pcorrect\u{a0}horse -mem=ZipCrypto"),
        ("password-aes", "Deflate -pcorrect\u{a0}horse -mem=AES256"),
        ("parts", "Copy -v30k"),
    ] {
        let name = format!("nanazip-{name}.zip");
        run("7z", "zip", &name, &format!("a -tzip OUT ALL -mm={method}"));
    }
    nanazip("zip", "nanazip-two-passwords.zip", "a -tzip OUT 日本語.txt notes.txt -pone");
    nanazip("zip", "nanazip-two-passwords.zip", "d OUT notes.txt");
    nanazip("zip", "nanazip-two-passwords.zip", "a -tzip OUT notes.txt -ptwo");
    for (name, options) in [
        ("lzma2", "-m0=LZMA2"),
        ("lzma", "-m0=LZMA"),
        ("ppmd", "-m0=PPMd"),
        ("bzip2", "-m0=BZip2"),
        ("deflate", "-m0=Deflate"),
        ("zstd", "-m0=zstd"),
        ("lz4", "-m0=lz4"),
        ("brotli", "-m0=brotli"),
        ("stored", "-m0=Copy"),
        ("not-solid", "-ms=off"),
        ("plain-header", "-mhc=off"),
        ("password-solid", "-pcorrect\u{a0}horse"),
        ("password-stored", "-m0=Copy -pcorrect\u{a0}horse"),
        ("password-hidden", "-pcorrect\u{a0}horse -mhe=on"),
        ("parts", "-m0=Copy -v20k"),
    ] {
        run("7z", "7z", &format!("nanazip-{name}.7z"), &format!("a -t7z OUT ALL {options}"));
    }
    fs::write(dir.path().join("program.exe"), program()).unwrap();
    for (name, options) in [
        ("bcj2", "-mf=BCJ2"),
        ("bcj", "-mf=BCJ -m0=LZMA"),
        ("arm64", "-mf=ARM64"),
        ("delta", "-mf=Delta:4"),
    ] {
        let name = format!("program-{name}.7z");
        run("7z", "7z", &name, &format!("a -t7z OUT program.exe {options}"));
    }
    fs::write(dir.path().join("long.txt"), long_text()).unwrap();
    nanazip("7z", "long-chunks.7z", "a -t7z OUT long.txt -m0=LZMA2:d64k:c1m -mmt4");
    nanazip("7z", "long-one-chunk.7z", "a -t7z OUT long.txt -m0=LZMA2:d1m -mmt1");
    windows("zip", "windows.zip", "-a --options zip:hdrcharset=UTF-8 -cf OUT ALL");
    nanazip("tar", "notes.txt.gz", "a -tgzip OUT notes.txt");
    nanazip("tar", "notes.txt.bz2", "a -tbzip2 OUT notes.txt");
    nanazip("tar", "notes.txt.xz", "a -txz OUT notes.txt");
    nanazip("tar", "notes.txt.zst", "a -tzstd OUT notes.txt");
    fs::copy(fixtures("tar/nanazip.tar"), dir.path().join("nanazip.tar")).unwrap();
    nanazip("tar", "nanazip.tar.lz4", "a -tlz4 OUT nanazip.tar");
    nanazip("tar", "nanazip.tar.br", "a -tbrotli OUT nanazip.tar");
    nanazip("tar", "notes.txt.lz4", "a -tlz4 OUT notes.txt");
    nanazip("tar", "notes.txt.br", "a -tbrotli OUT notes.txt");
}

/// With AES there is no checksum of the content. The library stops where the size says.
#[test]
fn a_size_that_is_too_small_does_not_cut_a_locked_file() {
    let mut bytes = fs::read(fixtures("zip").join("nanazip-password-aes.zip")).unwrap();
    let in_list = bytes.windows(9).rposition(|name| name == b"notes.txt").unwrap() - 46;
    assert_eq!(bytes[in_list..in_list + 4], *b"PK\x01\x02");
    bytes[in_list + 24] = 0;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.zip"), bytes).unwrap();
    let archive = open_with(&dir.path().join("a.zip"), "correct horse").unwrap();
    let report = extract(&archive, &dir.path().join("out"), &Default::default(), &()).unwrap();
    assert_eq!((report.files, report.skipped.len()), (4, 1), "{:?}", report.skipped);
    assert_eq!(report.skipped[0].path, Path::new("notes.txt"));
    assert_eq!(report.skipped[0].reason, "it has more data than its size says");
}

/// Some programs mark headers in a way of their own, but store long names like `tar`.
#[test]
fn long_names_after_every_kind_of_mark() {
    let name = "a long name, ".repeat(12) + "txt";
    let mut tar = Tar(Vec::new());
    tar.add("././@LongLink", b'L', "", format!("{name}\0").as_bytes()).file(&name, b"first");
    tar.file("short.txt", b"second");
    tar.add("././@LongLink", b'K', "", format!("{name}\0").as_bytes());
    tar.add("hard link", b'1', &name[..100], b"");
    for mark in [b"ustar\x0000", b"ustar  \0", b"ustar\0 \0", &[0; 8]] {
        let tar = tar.marked(mark).end();
        for (file, bytes) in [("a.tar", tar.clone()), ("a.tgz", gz(&tar))] {
            let (files, skipped) = extracted(file, &bytes);
            let mut want =
                pairs(&[(&*name, "first"), ("short.txt", "second"), ("hard link", "first")]);
            want.sort();
            assert_eq!((files, skipped), (want, vec![]), "{mark:?}");
        }
    }
}

/// The start of a long name can also be in a field of its own.
#[test]
fn names_in_two_parts_after_every_kind_of_mark() {
    for mark in [b"ustar\x0000", b"ustar\0\0\0", b"ustar\0 \0"] {
        let mut tar = Tar(Vec::new());
        tar.file("name.txt", b"content");
        tar.0[345..351].copy_from_slice(b"folder");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tar");
        fs::write(&path, tar.marked(mark).end()).unwrap();
        assert_eq!(Archive::open(&path).unwrap().entries()[0].path, "folder/name.txt", "{mark:?}");
    }
}

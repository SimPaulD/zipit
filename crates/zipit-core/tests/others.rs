//! Archives made by other programs. `fixtures/README.md` says which, and how.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use common::*;
use zipit_core::{Archive, Error, ExtractOptions, Password, extract, test_archive};
use zipit_testkit::{check_small_tree, write_small_tree};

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

/// Writes `content` as an archive and extracts it. Returns the files and folders, which
/// end with `/`, and what was left out.
fn extracted(name: &str, content: &[u8]) -> (Vec<(String, String)>, Vec<(String, String)>) {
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

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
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

/// Makes the samples again. Needs NanaZip's `7z` and Windows' own `tar`.
#[test]
#[ignore = "changes the samples"]
fn make_samples() {
    let dir = tempfile::tempdir().unwrap();
    write_small_tree(dir.path());
    let run = |program: &str, folder: &str, name: &str, options: &str| {
        let out = fixtures(folder).join(name);
        let _ = fs::remove_file(&out);
        let mut command = Command::new(program);
        for option in options.split(' ') {
            match option {
                "OUT" => command.arg(&out),
                "ALL" => command.args(listing(dir.path())),
                option => command.arg(option),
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
    nanazip("tar", "notes.txt.gz", "a -tgzip OUT notes.txt");
    nanazip("tar", "notes.txt.bz2", "a -tbzip2 OUT notes.txt");
    nanazip("tar", "notes.txt.xz", "a -txz OUT notes.txt");
    nanazip("tar", "notes.txt.zst", "a -tzstd OUT notes.txt");
}

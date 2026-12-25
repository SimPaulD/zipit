//! Archives that are damaged, or made to do harm.
//!
//! `PROPTEST_CASES` sets how many random cases each test tries; the default is 256.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index as Pick, select};
use rars::{ArchiveVersion, Builder};
use zipit_core::format::{ChunkRef, Entry, EntryKind, Index, Run, write_index};
use zipit_core::safe_path::safe_join;
use zipit_core::{
    Archive, Error, ExtractOptions, Mode, PackOptions, Password, Skipped, extract, pack,
    test_archive,
};
use zipit_testkit::{compare_trees, noise};

type Files = BTreeMap<String, Vec<u8>>;

/// A small good archive with a compressed and a stored block, and its files.
fn sample() -> &'static (Vec<u8>, Files) {
    static SAMPLE: OnceLock<(Vec<u8>, Files)> = OnceLock::new();
    SAMPLE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
        fs::create_dir_all(src.join("sub")).unwrap();
        let text = "a line of text that repeats\n".repeat(200).into_bytes();
        let files = [("text.txt", text), ("sub/noise.bin", noise("n", 5000)), ("empty", vec![])];
        for (name, data) in &files {
            fs::write(src.join(name), data).unwrap();
        }
        pack_to(&src, &out, Mode::Fast);
        let files = files.into_iter().map(|(name, data)| (name.to_owned(), data)).collect();
        (fs::read(&out).unwrap(), files)
    })
}

/// The same files in an archive with the password "secret".
fn locked_sample() -> &'static Vec<u8> {
    static SAMPLE: OnceLock<Vec<u8>> = OnceLock::new();
    SAMPLE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
        for (name, data) in &sample().1 {
            fs::create_dir_all(src.join(name).parent().unwrap()).unwrap();
            fs::write(src.join(name), data).unwrap();
        }
        let password = Some(Password::new("secret".into()));
        let opts = PackOptions { password, ..PackOptions::new(Mode::Fast) };
        pack(&[src], &out, &opts, &()).unwrap();
        fs::read(&out).unwrap()
    })
}

/// Tests and extracts whatever this is. Nothing may appear except the destination.
/// Returns what was extracted.
fn open_and_extract(bytes: &[u8]) -> Files {
    open_and_extract_as("a.zipit", "", bytes).map(|(files, _)| files).unwrap_or_default()
}

/// Also returns what was left out.
fn open_and_extract_as(
    name: &str,
    password: &str,
    bytes: &[u8],
) -> Result<(Files, Vec<Skipped>), Error> {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("one/two");
    fs::create_dir_all(&dir).unwrap();
    let (path, dest) = (dir.join(name), dir.join("dest"));
    fs::write(&path, bytes).unwrap();
    let password = (!password.is_empty()).then(|| Password::new(password.to_owned()));
    let archive = Archive::open_with(&path, password.as_ref(), &())?;
    let _ = test_archive(&archive, &());
    let opts = ExtractOptions { threads: 2, ..Default::default() };
    let result = extract(&archive, &dest, &opts, &());
    let mut expected = vec![name];
    if result.is_ok() {
        expected.push("dest");
    }
    expected.sort();
    assert_eq!(listing(&dir), expected, "{:?}", result.err());
    assert_eq!(
        (listing(outer.path()), listing(&outer.path().join("one"))),
        (vec!["one".into()], vec!["two".into()])
    );
    let report = result?;
    let files = files_in(&dest);
    fs::remove_dir_all(&dest).unwrap();
    change_it(&archive, password.as_ref(), bytes, &files);
    Ok((files, report.skipped))
}

/// Deletes something and adds something. That works, or the archive stays as it is. All other
/// files must be the same.
fn change_it(archive: &Archive, password: Option<&Password>, bytes: &[u8], files: &Files) {
    let outer = tempfile::tempdir().unwrap();
    let new = outer.path().join("brand new.txt");
    fs::write(&new, "new").unwrap();
    let entries = archive.entries();
    let deleted = entries.get(bytes.len() % entries.len().max(1)).map(|entry| entry.path.clone());
    let changes = zipit_core::Changes {
        delete: deleted.into_iter().collect(),
        add: vec![(new, String::new())],
        ..Default::default()
    };
    let opts = PackOptions { threads: 2, ..PackOptions::new(Mode::Fast) };
    let (path, dest) = (archive.path(), outer.path().join("dest"));
    let result = zipit_core::change(archive, &changes, &opts, &());
    assert_eq!(listing(path.parent().unwrap()).len(), 1, "{:?}", result.err());
    if result.is_err() {
        assert!(fs::read(path).unwrap() == bytes);
        return;
    }
    let archive = Archive::open_with(path, password, &()).unwrap();
    extract(&archive, &dest, &ExtractOptions { threads: 2, ..Default::default() }, &()).unwrap();
    let changed = files_in(&dest);
    assert_eq!(changed["brand new.txt"], b"new");
    for (name, data) in &changed {
        // What was deleted may have been in the way of another file.
        assert!(files.get(name).is_none_or(|before| before == data), "{name}");
    }
}

fn files_in(root: &Path) -> Files {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let name = e.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
            (name, fs::read(e.path()).unwrap())
        })
        .collect()
}

/// Names from pieces that attackers like and Windows treats specially.
fn hostile_name() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        3 => select(vec!["a", "A", "b", "folder", "日本", "sharp ß", "FOLDER~1"]).prop_map(String::from),
        1 => select(vec!["", ".", "..", "...", "CON", "nul.txt", "COM1", "C:", "a:b", "x::$DATA"])
            .prop_map(String::from),
        1 => select(vec!["trail.", "trail ", "back\\slash", "..\\..", "zero\0", "tab\t", "*", "?"])
            .prop_map(String::from),
        1 => (200usize..400).prop_map(|n| "x".repeat(n)),
    ];
    vec(part, 1..5).prop_map(|parts| parts.join("/"))
}

fn any_entry() -> impl Strategy<Value = Entry> {
    let runs = vec((0u32..20, 0u32..20), 0..5)
        .prop_map(|runs| runs.into_iter().map(|(first, count)| Run { first, count }).collect());
    let kind = prop_oneof![
        6 => runs.prop_map(|runs| EntryKind::File { size: 0, runs }),
        2 => Just(EntryKind::Dir),
        2 => (hostile_name(), any::<bool>())
            .prop_map(|(target, is_dir)| EntryKind::Link { target, is_dir }),
    ];
    (hostile_name(), kind, any::<i64>(), any::<bool>(), any::<bool>()).prop_map(
        |(path, kind, modified_ns, readonly, hidden)| Entry {
            path,
            kind,
            modified_ns,
            readonly,
            hidden,
        },
    )
}

/// A file list that points into the sample's real blocks. It is consistent, unless
/// one number in it was changed.
fn any_index() -> impl Strategy<Value = Index> {
    let chunks = vec((0u32..2, 0u32..4000, 1u32..1000), 1..20);
    let number = prop_oneof![any::<u64>(), 0u64..50, Just(u64::MAX), Just(u32::MAX.into())];
    (chunks, vec(any_entry(), 0..20), 0..20u8, number, any::<Pick>()).prop_map(
        |(mut chunks, mut entries, change, number, pick)| {
            chunks.sort_by_key(|c| c.0);
            let count = chunks.len() as u32;
            let mut chunks: Vec<_> = chunks
                .into_iter()
                .map(|(block, offset, len)| ChunkRef { block, offset, len })
                .collect();
            for entry in &mut entries {
                let EntryKind::File { size, runs } = &mut entry.kind else { continue };
                for run in runs {
                    run.first = run.first.min(count);
                    run.count = run.count.min(count - run.first);
                    let used = &chunks[run.first as usize..][..run.count as usize];
                    *size += used.iter().map(|c| u64::from(c.len)).sum::<u64>();
                }
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.zipit");
            fs::write(&path, &sample().0).unwrap();
            let mut blocks = index_of(&path).blocks;
            let (block, chunk) = (pick.index(blocks.len()), pick.index(chunks.len()));
            let entry = (!entries.is_empty()).then(|| pick.index(entries.len()));
            match change {
                0 => blocks[block].offset = number,
                1 => blocks[block].packed_len = number as u32,
                2 => blocks[block].raw_len = number as u32,
                3 => blocks[block].method = number as u8,
                4 => blocks[block].filters = vec![number as u8],
                5 => chunks[chunk].block = number as u32,
                6 => chunks[chunk].offset = number as u32,
                7 => chunks[chunk].len = number as u32,
                8 => {
                    if let Some(EntryKind::File { size, .. }) = entry.map(|i| &mut entries[i].kind)
                    {
                        *size = number;
                    }
                }
                9 => {
                    if let Some(EntryKind::File { runs, .. }) = entry.map(|i| &mut entries[i].kind)
                    {
                        runs.push(Run { first: number as u32, count: (number >> 32) as u32 });
                    }
                }
                _ => {}
            }
            Index { blocks, chunks, entries }
        },
    )
}

/// The sample's blocks, followed by `index` with correct checksums.
fn forge(index: &Index) -> Vec<u8> {
    let sample = &sample().0;
    let footer = sample.len() - 48;
    let index_offset = u64::from_le_bytes(sample[footer..footer + 8].try_into().unwrap());
    let mut bytes = sample[..index_offset as usize].to_vec();
    write_index(&mut bytes, index, index_offset).unwrap();
    bytes
}

fn any_mode() -> impl Strategy<Value = Mode> {
    select(vec![Mode::Fast, Mode::Balanced, Mode::Max])
}

/// Paths that Windows accepts.
fn name() -> impl Strategy<Value = String> {
    vec("[a-c]{1,2}|[A-Zà-ü0-9][ a-z.]{0,20}[a-z]", 1..4)
        .prop_map(|parts| parts.join("/"))
        // Some of them, such as Prn.a, are reserved.
        .prop_filter("not allowed", |name| safe_join(Path::new(""), name).is_ok())
}

fn content() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(Vec::new()),
        (0u32..5, 1usize..200_000).prop_map(|(seed, len)| noise(&seed.to_string(), len)),
        ("[a-z ]{1,40}", 1usize..200_000).prop_map(|(text, len)| text
            .bytes()
            .cycle()
            .take(len)
            .collect()),
    ]
}

/// These cases are far slower than the others, and nothing in them is hostile.
fn fewer_cases() -> ProptestConfig {
    let config = ProptestConfig::default();
    ProptestConfig { cases: config.cases.div_ceil(8), ..config }
}

proptest! {
    /// Every file that is extracted from a damaged archive is exactly right.
    #[test]
    fn random_damage_never_panics_or_escapes(
        edits in vec((any::<Pick>(), any::<u8>()), 1..20),
        cut in prop::option::weighted(0.2, any::<Pick>()),
    ) {
        let (good, files) = sample();
        let mut bytes = good.clone();
        for (at, value) in edits {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len()));
        }
        for (name, data) in open_and_extract(&bytes) {
            prop_assert!(files.get(&name) == Some(&data), "{name} is wrong");
        }
    }

    #[test]
    fn forged_indexes_never_panic_or_escape(index in any_index()) {
        open_and_extract(&forge(&index));
    }
}

proptest! {
    #![proptest_config(fewer_cases())]

    #[test]
    fn random_damage_with_a_password(
        edits in vec((any::<Pick>(), any::<u8>()), 1..4),
        spoils_list in any::<bool>(),
    ) {
        let mut bytes = locked_sample().clone();
        let len = if spoils_list { bytes.len() } else { 5000 };
        for (at, value) in edits {
            let at = at.index(len);
            bytes[at] = value;
        }
        if let Ok((files, _)) = open_and_extract_as("a.zipit", "secret", &bytes) {
            for (name, data) in files {
                prop_assert!(sample().1.get(&name) == Some(&data), "{name} is wrong");
            }
        }
    }

    #[test]
    fn random_trees_survive(files in vec((name(), content()), 0..30), mode in any_mode()) {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("src"), dir.path().join("a.zipit"));
        fs::create_dir(&src).unwrap();
        for (name, data) in files {
            let path = src.join(name);
            // Fails if the same name is already used for a file or folder.
            if fs::create_dir_all(path.parent().unwrap()).is_ok() && !path.exists() {
                fs::write(path, data).unwrap();
            }
        }
        pack_to(&src, &out, mode);
        let archive = Archive::open(&out).unwrap();
        prop_assert!(test_archive(&archive, &()).unwrap().is_empty());
        let report = extract(&archive, &dir.path().join("dest"), &Default::default(), &()).unwrap();
        prop_assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        prop_assert_eq!(compare_trees(&src, &dir.path().join("dest")), Ok(()));
    }
}

/// Makes sure that the forged lists above really reach the code that writes files.
#[test]
fn a_forged_but_consistent_index_is_extracted() {
    let runs = vec![Run { first: 0, count: 2 }, Run { first: 1, count: 1 }];
    let file = |path: &str| Entry {
        path: path.into(),
        kind: EntryKind::File { size: 40, runs: runs.clone() },
        modified_ns: 0,
        readonly: false,
        hidden: false,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.zipit");
    fs::write(&path, &sample().0).unwrap();
    let index = Index {
        blocks: index_of(&path).blocks,
        chunks: vec![
            ChunkRef { block: 0, offset: 2, len: 10 },
            ChunkRef { block: 1, offset: 100, len: 15 },
        ],
        entries: vec![file("../up"), file("good"), file("C:/x"), file("sub/good")],
    };
    let extracted = open_and_extract(&forge(&index));
    assert_eq!(extracted.keys().collect::<Vec<_>>(), ["good", "sub/good"]);
    assert_eq!(extracted["good"].len(), 40);
    assert_eq!(extracted["good"], extracted["sub/good"]);
}

/// A sample from `fixtures` and the password for it.
type Sample = (&'static str, &'static str);

const TARS: &[Sample] = &[
    ("tar/windows.tar.gz", ""),
    ("tar/windows.tar.bz2", ""),
    ("tar/windows.tar.xz", ""),
    ("tar/windows.tar.zst", ""),
    ("tar/notes.txt.gz", ""),
    ("tar/notes.txt.bz2", ""),
    ("tar/notes.txt.xz", ""),
    ("tar/notes.txt.zst", ""),
    ("tar/windows.tar.lz", ""),
    ("tar/nanazip.tar.lz4", ""),
    ("tar/notes.txt.lz4", ""),
];
/// Damage in these can't always be seen.
const UNCHECKED: &[Sample] = &[
    ("tar/nanazip.tar.br", ""),
    ("tar/windows.tar.Z", ""),
    ("tar/notes.txt.br", ""),
    ("iso/windows.iso.xz", ""),
    ("iso/windows-links.iso.xz", ""),
    ("iso/imapi-joliet.iso.xz", ""),
    ("iso/imapi-udf102.iso.xz", ""),
    ("cab/stored.cab", ""),
    ("cab/mszip.cab", ""),
    ("cab/lzx15.cab", ""),
    ("cab/lzx21.cab", ""),
    ("lzh/level0.lzh", ""),
    ("lzh/level1.lzh", ""),
    ("lzh/level2.lzh", ""),
    ("unix/octal.cpio.xz", ""),
    ("unix/binary.cpio.xz", ""),
    ("unix/package.deb", ""),
    ("unix/package.rpm", ""),
];
/// These have good checksums, but not of everything, so what is missing isn't always noticed.
const PARTLY: &[Sample] = &[
    ("wim/nanazip.wim", ""),
    ("arj/stored.arj", ""),
    ("arj/method1.arj", ""),
    ("arj/method4.arj", ""),
];
const ZIPS: &[Sample] = &[
    ("zip/explorer.zip", ""),
    ("zip/nanazip-bzip2.zip", ""),
    ("zip/nanazip-deflate.zip", ""),
    ("zip/nanazip-deflate64.zip", ""),
    ("zip/nanazip-lzma.zip", ""),
    ("zip/nanazip-ppmd.zip", ""),
    ("zip/nanazip-stored.zip", ""),
    ("zip/nanazip-xz.zip", ""),
    ("zip/nanazip-zstd.zip", ""),
    ("zip/nanazip-password-aes.zip", "correct horse"),
    ("zip/nanazip-password-classic.zip", "correct horse"),
];
const SEVEN_ZIPS: &[Sample] = &[
    ("7z/nanazip-brotli.7z", ""),
    ("7z/nanazip-bzip2.7z", ""),
    ("7z/nanazip-deflate.7z", ""),
    ("7z/nanazip-lz4.7z", ""),
    ("7z/nanazip-lzma.7z", ""),
    ("7z/nanazip-lzma2.7z", ""),
    ("7z/nanazip-not-solid.7z", ""),
    ("7z/nanazip-plain-header.7z", ""),
    ("7z/nanazip-ppmd.7z", ""),
    ("7z/nanazip-zstd.7z", ""),
    ("7z/program-bcj2.7z", ""),
    ("7z/program-delta.7z", ""),
    ("7z/nanazip-password-solid.7z", "correct horse"),
    ("7z/nanazip-password-hidden.7z", "correct horse"),
];
const RARS: &[Sample] = &[
    ("rar/rar3_lowdist_reset.rar", ""),
    ("rar/rar4_encrypted.rar", "password"),
    ("rar/rar4_solid_encrypted_filenames.rar", "password"),
    ("rar/rar5_blake2.rar", ""),
    ("rar/rar5_encrypted_filenames.rar", "password"),
    ("rar/rar5_hardlink.rar", ""),
    ("rar/rar5_multiple_files_solid.rar", ""),
    ("rar/rar5_solid_encrypted.rar", "password"),
    ("rar/rar5_stored_manyfiles.rar", ""),
    ("rar/rar5_win32.rar", ""),
    ("rar/rar_compress_best.rar", ""),
    ("rar/rar_multi_lzss_blocks.rar", ""),
    ("rar/rar_unicode.rar", ""),
    ("rar/rar_windows.rar", ""),
];

/// The bytes of a sample, and the files that come out of it.
fn good(sample: Sample) -> &'static (Vec<u8>, Files) {
    static GOOD: Mutex<BTreeMap<&str, &(Vec<u8>, Files)>> = Mutex::new(BTreeMap::new());
    let (file, password) = sample;
    if let Some(good) = GOOD.lock().unwrap().get(file) {
        return good;
    }
    let bytes = fixture(file);
    let (files, _) = open_and_extract_as(file_name(file), password, &bytes).unwrap();
    assert!(!files.is_empty(), "{file}");
    let good = Box::leak(Box::new((bytes, files)));
    GOOD.lock().unwrap().insert(file, good);
    good
}

/// Disc images are mostly empty, so they are kept compressed.
fn fixture(file: &str) -> Vec<u8> {
    let bytes = fs::read(Path::new("tests/fixtures").join(file)).unwrap();
    if !file.ends_with(".iso.xz") {
        return bytes;
    }
    let mut image = Vec::new();
    lzma_rust2::XzReader::new(&bytes[..], true).read_to_end(&mut image).unwrap();
    image
}

fn file_name(file: &str) -> &str {
    let name = file.rsplit('/').next().unwrap();
    if name.ends_with(".iso.xz") { "a.iso" } else { name }
}

/// One change to the bytes of an archive.
#[derive(Clone, Debug)]
enum Change {
    Set(Vec<u8>),
    Insert(Vec<u8>),
    Remove(usize),
}

/// Where to change what. `true` is for a place in one of the headers.
type Changes = Vec<(bool, Pick, Change)>;

fn some_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => vec(any::<u8>(), 1..3),
        2 => (select(vec![0, 1, 0x7f, 0x80, 0xff]), 1usize..9).prop_map(|(byte, n)| vec![byte; n]),
        1 => vec(any::<u8>(), 3..30),
    ]
}

fn changes(only_set: bool) -> impl Strategy<Value = Changes> {
    let other = if only_set { 0 } else { 1 };
    let change = prop_oneof![
        6 => some_bytes().prop_map(Change::Set),
        other => some_bytes().prop_map(Change::Insert),
        other => (1usize..100).prop_map(Change::Remove),
    ];
    vec((any::<bool>(), any::<Pick>(), change), 1..6)
}

fn change(bytes: &mut Vec<u8>, headers: &[Range<usize>], changes: Changes) {
    let in_headers: Vec<usize> = headers.iter().cloned().flatten().collect();
    for (in_header, at, change) in changes {
        let at = match in_header && !in_headers.is_empty() {
            true => in_headers[at.index(in_headers.len())].min(bytes.len()),
            false => at.index(bytes.len() + 1),
        };
        let until = |len: usize| (at + len).min(bytes.len());
        match change {
            Change::Set(new) => {
                let end = until(new.len());
                bytes[at..end].copy_from_slice(&new[..end - at]);
            }
            Change::Insert(new) => drop(bytes.splice(at..at, new)),
            Change::Remove(len) => drop(bytes.drain(at..until(len))),
        }
    }
}

/// A damaged archive must fail in time, whatever it claims to hold.
fn in_time<T>(sample: &str, action: impl Fn() -> T) -> T {
    let timed = || {
        let start = Instant::now();
        (action(), start.elapsed())
    };
    // While the other tests write gigabytes, Windows sometimes needs 10 seconds for a few small
    // files, whoever writes them. Alone, no case takes 2 seconds.
    let limit = Duration::from_secs(60);
    let (result, took) = match timed() {
        (_, took) if took >= limit => timed(),
        in_time => in_time,
    };
    assert!(took < limit, "{sample} took {took:?}");
    result
}

/// Damages a sample and extracts it.
fn damaged(
    sample: Sample,
    changes: Changes,
    cut: Option<Pick>,
) -> Result<(Files, Vec<Skipped>), Error> {
    let mut bytes = good(sample).0.clone();
    change(&mut bytes, &headers(sample.0, &good(sample).0), changes);
    if let Some(cut) = cut {
        bytes.truncate(cut.index(bytes.len() + 1));
    }
    in_time(sample.0, || open_and_extract_as(file_name(sample.0), sample.1, &bytes))
}

fn maybe_cut() -> impl Strategy<Value = Option<Pick>> {
    prop::option::weighted(0.2, any::<Pick>())
}

proptest! {
    /// Their only checksum is about everything.
    #[test]
    fn damaged_compressed_files(sample in select(TARS), changes in changes(false), cut in maybe_cut()) {
        if let Ok((files, skipped)) = damaged(sample, changes, cut) && skipped.is_empty() {
            prop_assert!(files == good(sample).1, "{} files", files.len());
        }
    }

    #[test]
    fn damaged_files_without_checksums(sample in select(UNCHECKED), changes in changes(false), cut in maybe_cut()) {
        let _ = damaged(sample, changes, cut);
    }

    #[test]
    fn what_comes_out_is_right(sample in select(PARTLY), changes in changes(false), cut in maybe_cut()) {
        for (name, data) in damaged(sample, changes, cut).unwrap_or_default().0 {
            prop_assert!(good(sample).1.get(&name) == Some(&data), "{name} is wrong");
        }
    }

    /// Nothing protects the names.
    #[test]
    fn damaged_zip_files(sample in select(ZIPS), changes in changes(false), cut in maybe_cut()) {
        for (name, data) in damaged(sample, changes, cut).unwrap_or_default().0 {
            prop_assert!(good(sample).1.values().any(|good| *good == data), "{name} is wrong");
        }
    }

    #[test]
    fn damaged_seven_zip_files(sample in select(SEVEN_ZIPS), changes in changes(false), cut in maybe_cut()) {
        for (name, data) in damaged(sample, changes, cut).unwrap_or_default().0 {
            prop_assert!(good(sample).1.get(&name) == Some(&data), "{name} is wrong");
        }
    }

    /// Older ones protect the names with 16 bits only, which chance gets right sometimes.
    #[test]
    fn damaged_rar_files(sample in select(RARS), changes in changes(false), cut in maybe_cut()) {
        for (name, data) in damaged(sample, changes, cut).unwrap_or_default().0 {
            prop_assert!(good(sample).1.values().any(|good| *good == data), "{name} is wrong");
        }
    }

    /// Whoever makes an archive to do harm also makes its checksums right.
    #[test]
    fn forged_archives_never_panic_or_escape(
        sample in select(vec![
            "a.tar",
            "a.tar.gz",
            "7z/nanazip-plain-header.7z",
            "7z/program-bcj2.7z",
            "a.7z",
            "rar/rar4_encrypted.rar",
            "rar/rar5_hardlink.rar",
            "rar/rar5_multiple_files_solid.rar",
            "rar/rar5_symlink.rar",
            "rar/rar5_win32.rar",
            "rar/rar_compress_best.rar",
            "rar/rar_unicode.rar",
            "iso/imapi-udf102.iso.xz",
            "iso/imapi-udf250.iso.xz",
        ]),
        changes in changes(true),
        password in select(vec!["", "password"]),
    ) {
        let mut bytes = match sample {
            "a.tar" | "a.tar.gz" => many_kinds_of_tar_entries(),
            "a.7z" => seven_zip_with(&["a.txt", "folder/b.txt"]),
            _ => fixture(sample),
        };
        let headers = headers(sample, &bytes);
        change(&mut bytes, &headers, changes);
        make_checksums_right(sample, &headers, &mut bytes);
        if sample.ends_with(".gz") {
            bytes = gz(&bytes);
        }
        let _ = in_time(sample, || open_and_extract_as(file_name(sample), password, &bytes));
    }
}

fn many_kinds_of_tar_entries() -> Vec<u8> {
    let mut tar = Tar::default();
    let long = format!("{}end.txt\0", "long/".repeat(30));
    tar.add("folder/", b'5', "", b"").file("folder/a.txt", &[b'a'; 700]);
    tar.add("././@LongLink", b'L', "", long.as_bytes()).file("cut", b"content");
    tar.add("x", b'x', "", b"19 path=long/path/\n21 mtime=1000000000\n").file("x", b"content");
    tar.add("hard", b'1', "folder/a.txt", b"").add("symbolic", b'2', "folder/a.txt", b"");
    tar.end()
}

const COPY: &[u8] = &[0];

fn seven_zip_with(names: &[&str]) -> Vec<u8> {
    let files: Vec<_> = names.iter().map(|&name| (name, 1)).collect();
    let packed = vec![b'x'; files.len()];
    let empty = &[("empty", false), ("deleted", true)];
    SevenZip { method: (COPY, &[]), packed: &packed, files: &files, empty }.bytes()
}

/// The library that makes these refuses hostile names, so they are put in afterwards.
fn rar_with(version: ArchiveVersion, names: &[&str]) -> Vec<u8> {
    let mut rar = Builder::new(version);
    let harmless = |i: usize| vec![b'a' + i as u8; names[i].len()];
    for i in 0..names.len() {
        rar.add_bytes(harmless(i), b"x".to_vec(), None, None).unwrap();
    }
    let mut bytes = rar.to_bytes().unwrap();
    let headers = headers("a.rar", &bytes);
    for (i, name) in names.iter().enumerate() {
        let mut places = headers.iter().cloned().flatten();
        let at = places.find(|&at| bytes[at..].starts_with(&harmless(i))).unwrap();
        bytes[at..at + name.len()].copy_from_slice(name.as_bytes());
    }
    make_checksums_right("a.rar", &headers, &mut bytes);
    bytes
}

fn little_endian(bytes: &[u8]) -> usize {
    bytes.iter().rev().fold(0, |all, &byte| all << 8 | usize::from(byte))
}

/// Reads a number of RAR 5: 7 bits per byte. Also returns where the next one starts.
fn variable(bytes: &[u8], mut at: usize) -> (usize, usize) {
    let (mut number, mut shift) = (0, 0);
    while let Some(&byte) = bytes.get(at) {
        number |= usize::from(byte & 0x7f).checked_shl(shift).unwrap_or(0);
        (at, shift) = (at + 1, shift + 7);
        if byte < 0x80 {
            break;
        }
    }
    (number, at)
}

/// The parts of a good archive that describe its files.
fn headers(name: &str, bytes: &[u8]) -> Vec<Range<usize>> {
    let len = bytes.len();
    let mut headers = Vec::new();
    if name.ends_with(".zip") {
        headers.push(little_endian(&bytes[len - 6..len - 2])..len);
    } else if name.ends_with(".7z") {
        headers.extend([0..32, 32 + little_endian(&bytes[12..20])..len]);
    } else if name.contains("udf") {
        let is_tag = |&at: &usize| udf_tag(bytes, at).is_some_and(|tag| tag == bytes[at..at + 16]);
        let tags = (0..len - 16).step_by(4).filter(is_tag);
        headers.extend(tags.map(|at| at..at + 16 + little_endian(&bytes[at + 10..at + 12])));
    } else if name.contains(".iso") {
        // The lists come first.
        let sectors = (16..(len / 2048).min(100)).map(|number| number * 2048..(number + 1) * 2048);
        headers
            .extend(sectors.filter(|sector| bytes[sector.clone()].iter().any(|&byte| byte != 0)));
    } else if name.starts_with("a.tar") {
        let mut at = 0;
        while bytes[at] != 0 {
            headers.push(at..at + 512);
            let size = str::from_utf8(&bytes[at + 124..at + 135]).unwrap();
            at += 512 + usize::from_str_radix(size, 8).unwrap().next_multiple_of(512);
        }
    } else if bytes.starts_with(b"Rar!\x1a\x07\x01") {
        let mut at = 8;
        // Encrypted names look like nonsense here, and end this soon.
        while at + 7 < len {
            let (size, start) = variable(bytes, at + 4);
            let (_, flags_at) = variable(bytes, start);
            let (flags, mut next) = variable(bytes, flags_at);
            if flags & 1 != 0 {
                next = variable(bytes, next).1;
            }
            let data = if flags & 2 != 0 { variable(bytes, next).0 } else { 0 };
            headers.push(at..start.saturating_add(size).min(len));
            at = start.saturating_add(size).saturating_add(data);
        }
    } else if bytes.starts_with(b"Rar!") {
        let mut at = 7;
        while at + 7 <= len {
            let size = little_endian(&bytes[at + 5..at + 7]).max(7);
            let has_data = bytes[at + 4] & 0x80 != 0 && at + 11 <= len;
            let data = if has_data { little_endian(&bytes[at + 7..at + 11]) } else { 0 };
            headers.push(at..(at + size).min(len));
            at += size + data;
        }
    }
    headers
}

/// The tag that belongs here if this is a part of a UDF image.
fn udf_tag(bytes: &[u8], at: usize) -> Option<[u8; 16]> {
    let mut tag: [u8; 16] = *bytes[at..].first_chunk()?;
    let covered = bytes.get(at + 16..)?.get(..little_endian(&tag[10..12]))?;
    if covered.is_empty() || !matches!(little_endian(&tag[..2]), 1..=8 | 256..=266) {
        return None;
    }
    let crc = covered.iter().fold(0u16, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| {
            if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 }
        })
    });
    tag[8..10].copy_from_slice(&crc.to_le_bytes());
    tag[4] = 0;
    tag[4] = tag.iter().fold(0, |sum, &byte| sum.wrapping_add(byte));
    Some(tag)
}

fn make_checksums_right(name: &str, headers: &[Range<usize>], bytes: &mut [u8]) {
    let len = bytes.len();
    let crc = |data: &[u8]| {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        crc.sum().to_le_bytes()
    };
    if name.ends_with(".7z") {
        let start = little_endian(&bytes[12..20]).saturating_add(32).min(len);
        let end = little_endian(&bytes[20..28]).saturating_add(start).min(len);
        let sum = crc(&bytes[start..end]);
        bytes[28..32].copy_from_slice(&sum);
        let sum = crc(&bytes[12..32]);
        bytes[8..12].copy_from_slice(&sum);
        return;
    }
    // From the end, because one may be inside of another.
    for Range { start: at, .. } in headers.iter().rev().cloned() {
        if name.contains("udf") {
            if let Some(tag) = udf_tag(bytes, at) {
                bytes[at..at + 16].copy_from_slice(&tag);
            }
        } else if name.starts_with("a.tar") {
            bytes[at + 148..at + 156].fill(b' ');
            let sum: u32 = bytes[at..at + 512].iter().map(|&byte| u32::from(byte)).sum();
            bytes[at + 148..at + 155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        } else if bytes[6] == 1 {
            let (size, start) = variable(bytes, at + 4);
            let sum = crc(&bytes[at + 4..start.saturating_add(size).min(len)]);
            bytes[at..at + 4].copy_from_slice(&sum);
        } else {
            let end = (at + little_endian(&bytes[at + 5..at + 7]).max(7)).min(len);
            let sum = crc(&bytes[at + 2..end]);
            bytes[at..at + 2].copy_from_slice(&sum[..2]);
        }
    }
}

/// Makes sure that the forged archives above are only refused for what was changed.
#[test]
fn checksums_can_be_made_right() {
    // Changes the name of a file.
    for (file, old, new) in [
        ("7z/nanazip-plain-header.7z", &b"n\0o\0t\0e\0s\0"[..], &b"v\0o\0t\0e\0s\0"[..]),
        ("rar/rar5_win32.rar", b"test1", b"best1"),
        ("rar/rar_windows.rar", b"test.txt", b"best.txt"),
        ("iso/imapi-udf102.iso.xz", b"\0n\0o\0t\0e\0s", b"\0v\0o\0t\0e\0s"),
        ("iso/imapi-udf250.iso.xz", b"\0n\0o\0t\0e\0s", b"\0v\0o\0t\0e\0s"),
    ] {
        let (whole, files) = good((file, ""));
        let headers = headers(file, whole);
        let mut bytes = whole.clone();
        let mut places = headers.iter().cloned().flatten();
        let at = places.find(|&at| whole[at..].starts_with(old)).unwrap();
        bytes[at..at + new.len()].copy_from_slice(new);
        let before = open_and_extract_as(file_name(file), "", &bytes);
        assert!(!before.is_ok_and(|(_, skipped)| skipped.is_empty()), "{file}");
        make_checksums_right(file, &headers, &mut bytes);
        let (changed, _) = open_and_extract_as(file_name(file), "", &bytes).unwrap();
        assert_eq!(changed.len(), files.len(), "{file}");
        assert_ne!(changed.keys().collect::<Vec<_>>(), files.keys().collect::<Vec<_>>());
    }
}

#[test]
fn a_cut_archive_gives_what_it_can_or_says_why_not() {
    let cut = |file: &'static str, tenths: usize| {
        let bytes = &good((file, "")).0;
        open_and_extract_as(file_name(file), "", &bytes[..bytes.len() * tenths / 10])
    };
    for file in ["tar/windows.tar.gz", "rar/rar5_stored_manyfiles.rar", "rar/rar_compress_best.rar"]
    {
        let whole = &good((file, "")).1;
        let mut counts = Vec::new();
        let mut parts_of_files = 0;
        for tenths in 3..10 {
            let (files, skipped) = cut(file, tenths).unwrap();
            assert!(files.iter().all(|(name, data)| whole.get(name) == Some(data)), "{file}");
            let archive = skipped.iter().find(|item| item.path == Path::new(file_name(file)));
            let reason = "the archive is cut short or damaged, so files may be missing";
            assert_eq!(archive.expect(file).reason, reason, "{file}");
            parts_of_files += skipped.len() - 1;
            counts.push(files.len());
        }
        assert!(counts.is_sorted() && counts[6] > counts[0], "{file}: {counts:?}");
        assert!(parts_of_files > 0, "{file}");
    }
    // Only the mark at its end is missing.
    let (bytes, files) = good(("rar/rar5_win32.rar", ""));
    let (all, skipped) = open_and_extract_as("a.rar", "", &bytes[..bytes.len() - 2]).unwrap();
    assert!(all == *files && skipped.is_empty(), "{skipped:?}");
    for file in ["zip/nanazip-deflate.zip", "7z/nanazip-lzma2.7z", "7z/nanazip-plain-header.7z"] {
        let result = cut(file, 5);
        assert!(matches!(result, Err(Error::Damaged(_))), "{file}: {result:?}");
    }
}

#[test]
fn names_that_lead_outside_are_left_out_of_every_type() {
    let hostile =
        [r"..\..\x", r"C:\x", r"\\server\share\x", "a/../../x", "x:stream", "C:x", "../x"];
    let names = [&hostile[..], &["good"]].concat();
    let mut tar = Tar::default();
    let mut zip = Zip::default();
    for name in &names {
        tar.file(name, b"x");
        zip.add(&ZipFile { name: name.as_bytes(), data: b"x", ..Default::default() });
    }
    for (file, bytes) in [
        ("a.tar", tar.end()),
        ("a.tgz", gz(&tar.end())),
        ("a.zip", zip.end(0)),
        ("a.7z", seven_zip_with(&names)),
        ("a.rar", rar_with(ArchiveVersion::Rar50, &names)),
        ("b.rar", rar_with(ArchiveVersion::Rar40, &names)),
    ] {
        let (mut files, skipped) = open_and_extract_as(file, "", &bytes).unwrap();
        files.remove("empty");
        assert_eq!(files.into_iter().collect::<Vec<_>>(), [("good".into(), b"x".into())], "{file}");
        assert_eq!(skipped.len(), hostile.len(), "{file}: {skipped:#?}");
    }
}

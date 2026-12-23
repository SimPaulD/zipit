//! Archives that are damaged, or made to do harm.
//!
//! `PROPTEST_CASES` sets how many random cases each test tries; the default is 256.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use common::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::{Index as Pick, select};
use zipit_core::format::{ChunkRef, Entry, EntryKind, Index, Run, write_index};
use zipit_core::safe_path::safe_join;
use zipit_core::{Archive, ExtractOptions, Mode, extract, test_archive};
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

/// Tests and extracts whatever this is. Nothing may appear except the destination.
/// Returns what was extracted.
fn open_and_extract(bytes: &[u8]) -> Files {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("one/two");
    fs::create_dir_all(&dir).unwrap();
    let (path, dest) = (dir.join("a.zipit"), dir.join("dest"));
    fs::write(&path, bytes).unwrap();
    let Ok(archive) = Archive::open(&path) else { return BTreeMap::new() };
    let _ = test_archive(&archive, &());
    let opts = ExtractOptions { threads: 2, ..Default::default() };
    let result = extract(&archive, &dest, &opts, &());
    let expected: &[&str] = if result.is_ok() { &["a.zipit", "dest"] } else { &["a.zipit"] };
    assert_eq!(listing(&dir), expected, "{:?}", result.err());
    assert_eq!(
        (listing(outer.path()), listing(&outer.path().join("one"))),
        (vec!["one".into()], vec!["two".into()])
    );
    if result.is_ok() { files_in(&dest) } else { BTreeMap::new() }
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

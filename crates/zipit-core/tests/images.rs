//! Disc images of other programs, and ones that no program would make.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::*;
use zipit_core::format::EntryKind;
use zipit_core::{Archive, Error, ExtractOptions, Kind, Skipped, extract};
use zipit_testkit::{SMALL_TREE_DATE, check_small_tree, noise, small_tree, write_small_tree};

const SECTOR: usize = 2048;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/iso")
}

/// They are mostly empty, so they are kept compressed.
fn image(name: &str) -> Vec<u8> {
    let packed = fs::read(fixtures().join(format!("{name}.iso.xz"))).unwrap();
    let mut image = Vec::new();
    lzma_rust2::XzReader::new(&packed[..], true).read_to_end(&mut image).unwrap();
    image
}

type Files = BTreeMap<String, Vec<u8>>;

/// The files, and folders with a `/` at their end.
fn extracted(image: &[u8]) -> Result<(Files, Vec<Skipped>), Error> {
    let dir = tempfile::tempdir().unwrap();
    let (path, dest) = (dir.path().join("a.iso"), dir.path().join("out"));
    fs::write(&path, image).unwrap();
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

fn names(files: &Files) -> Vec<&str> {
    files.keys().map(String::as_str).collect()
}

fn in_a_second<T>(action: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = action();
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    result
}

#[test]
fn images_of_other_programs() {
    let dir = tempfile::tempdir().unwrap();
    for name in
        ["windows", "windows-joliet", "imapi-joliet", "imapi-udf102", "imapi-udf250", "imapi-all"]
    {
        let path = dir.path().join(format!("{name}.iso"));
        fs::write(&path, image(name)).unwrap();
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.kind(), Kind::Iso);
        assert!(archive.left_out().is_empty(), "{name}: {:?}", archive.left_out());
        let dest = dir.path().join(name);
        let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        assert!(report.skipped.is_empty(), "{name}: {:?}", report.skipped);
        check_small_tree(&dest, Duration::from_secs(1)).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn short_names_are_used_if_there_are_no_others() {
    let (files, skipped) = extracted(&image("windows-short")).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    assert!(files["NOTES.TXT"] == small_tree()["notes.txt"]);
    assert!(files["FOLDER/NOISE.BIN"] == small_tree()["folder/noise.bin"]);
    assert!(files.contains_key("EMPTY_FO/") && files["EMPTY"].is_empty(), "{:?}", names(&files));
}

#[test]
fn links_and_long_and_deep_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    fs::write(&path, image("windows-links")).unwrap();
    let archive = Archive::open(&path).unwrap();
    let entry = |name: &str| archive.entries().iter().find(|entry| entry.path == name).unwrap();
    let link = |target: &str, is_dir| EntryKind::Link { target: target.to_owned(), is_dir };
    assert_eq!(entry("link").kind, link("target.txt", false));
    assert_eq!(entry("folder/up").kind, link("../target.txt", false));
    assert_eq!(entry("to folder").kind, link("folder", true));
    assert_eq!(entry("outside").kind, link("/etc/x", false));
    assert_eq!(entry("longlink").kind, link(&long_target(), false));
    assert_eq!(entry(&deep_name()).file_size(), Some(4));
    assert_eq!(entry(&format!("long/{}.txt", "n".repeat(200))).file_size(), Some(4));
    let dates = archive.entries().iter().map(|entry| entry.modified_ns);
    let wanted = SMALL_TREE_DATE.as_nanos() as i64;
    assert!(dates.clone().filter(|&date| date == wanted).count() >= dates.len() - 2);
}

fn long_target() -> String {
    (0..60).map(|n| format!("part{n:03}")).collect::<Vec<_>>().join("/")
}

/// Deeper than the oldest version of the type can be.
fn deep_name() -> String {
    (0..12).map(|n| format!("d{n}/")).collect::<String>() + "deep.txt"
}

/// Replaces this name in the list of Joliet, where it must be.
fn rename(image: &mut [u8], old: &[u8], new: &[u8]) {
    // In UDF a 16 comes before it.
    let is_name = |&at: &usize| image[at..].starts_with(old) && image[at - 1] != 16;
    let places: Vec<_> = (1..image.len()).filter(is_name).collect();
    assert!(!places.is_empty());
    places.iter().for_each(|&at| image[at..at + new.len()].copy_from_slice(new));
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

#[test]
fn the_best_list_of_names_is_used() {
    let has = |image: &[u8], name: &str| extracted(image).unwrap().0.contains_key(name);
    let (old, new) = (wide("notes.txt"), wide("votes.txt"));
    let mut both = image("windows-ascii");
    rename(&mut both, &old, &new);
    assert!(has(&both, "notes.txt") && !has(&both, "votes.txt"));
    let mut all = image("imapi-all");
    rename(&mut all, &old, &new);
    assert!(has(&all, "notes.txt") && !has(&all, "votes.txt"));
    // Without a list of UDF that can be read, the next one is better than nothing.
    let mut broken = all.clone();
    for at in (0..broken.len()).step_by(SECTOR) {
        if broken[at..].starts_with(&[2, 0]) {
            broken[at..at + 16].fill(0);
        }
    }
    assert!(has(&broken, "votes.txt"));
    // Programs that can't write a letter in the list of Rock Ridge put a `?` there.
    assert!(has(&image("windows"), "日本語.txt"));
}

/// The parts of an ISO 9660 image that matter.
struct Iso(Vec<u8>);

impl Iso {
    const ROOT: u32 = 20;

    fn new(root: &[Vec<u8>]) -> Self {
        let mut iso = Self(vec![0; 40 * SECTOR]);
        let volume = &mut iso.0[16 * SECTOR..];
        volume[..6].copy_from_slice(b"\x01CD001");
        volume[6] = 1;
        volume[128..130].copy_from_slice(&2048u16.to_le_bytes());
        volume[156..190].copy_from_slice(&Self::record(b"\0", Self::ROOT, 2048, 2));
        volume[SECTOR..][..7].copy_from_slice(b"\xffCD001\x01");
        iso.folder(Self::ROOT, root);
        iso
    }

    /// `flags` are 2 for a folder and 0x80 if the next one is a part of the same file.
    fn record(name: &[u8], at: u32, len: u32, flags: u8) -> Vec<u8> {
        let mut record = vec![0; 33];
        record[2..6].copy_from_slice(&at.to_le_bytes());
        record[10..14].copy_from_slice(&len.to_le_bytes());
        record[18..25].copy_from_slice(&[121, 3, 4, 5, 6, 8, 0]);
        record[25] = flags;
        record[32] = name.len() as u8;
        record.extend(name);
        record.resize(record.len().next_multiple_of(2), 0);
        record[0] = record.len() as u8;
        record
    }

    fn folder(&mut self, at: u32, records: &[Vec<u8>]) -> &mut Self {
        let own = [Self::record(b"\0", at, 2048, 2), Self::record(b"\x01", at, 2048, 2)];
        self.data(at, &[own.concat(), records.concat()].concat())
    }

    fn data(&mut self, at: u32, data: &[u8]) -> &mut Self {
        let at = at as usize * SECTOR;
        self.0.resize(self.0.len().max(at + data.len().next_multiple_of(SECTOR)), 0);
        self.0[at..at + data.len()].copy_from_slice(data);
        self
    }
}

#[test]
fn a_file_in_three_places_is_one_file() {
    let data = noise("three", 2 * SECTOR + 100);
    let mut iso = Iso::new(&[
        Iso::record(b"BIG.BIN;1", 30, 2048, 0x80),
        Iso::record(b"BIG.BIN;1", 25, 2048, 0x80),
        Iso::record(b"BIG.BIN;1", 35, 100, 0),
        Iso::record(b"NEXT.;1", 30, 5, 0),
    ]);
    iso.data(30, &data[..SECTOR]).data(25, &data[SECTOR..2 * SECTOR]).data(35, &data[2 * SECTOR..]);
    let (files, skipped) = extracted(&iso.0).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(names(&files), ["BIG.BIN", "NEXT"]);
    assert!(files["BIG.BIN"] == data && files["NEXT"] == data[..5]);
}

#[test]
fn a_file_outside_the_image_is_reported() {
    let mut iso = Iso::new(&[
        Iso::record(b"A.TXT;1", 5000, 10, 0),
        Iso::record(b"B.TXT;1", 30, 5, 0),
        Iso::record(b"C.TXT;1", 39, 4000, 0),
        Iso::record(b"D.TXT;1", u32::MAX, u32::MAX, 0),
        Iso::record(b"FOLDER", 6000, 2048, 2),
    ]);
    iso.data(30, b"hello");
    let (files, skipped) = in_a_second(|| extracted(&iso.0)).unwrap();
    assert_eq!(names(&files), ["B.TXT", "FOLDER/"]);
    let mut skipped: Vec<_> = skipped.iter().map(|item| item.path.to_str().unwrap()).collect();
    skipped.sort_unstable();
    assert_eq!(skipped, ["A.TXT", "C.TXT", "D.TXT", "FOLDER"]);
}

#[test]
fn folders_in_a_circle_end() {
    let mut iso = Iso::new(&[Iso::record(b"A", 21, 2048, 2), Iso::record(b"SELF", 20, 2048, 2)]);
    iso.folder(21, &[Iso::record(b"B", 20, 2048, 2), Iso::record(b"C.TXT;1", 30, 5, 0)]);
    let (files, skipped) = in_a_second(|| extracted(&iso.0)).unwrap();
    assert_eq!(names(&files), ["A/", "A/B/", "A/C.TXT", "SELF/"]);
    assert_eq!(skipped.len(), 2, "{skipped:?}");
}

fn count(image: &[u8]) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    fs::write(&path, image).unwrap();
    in_a_second(|| Archive::open(&path)).unwrap().entries().len()
}

#[test]
fn folders_can_be_very_deep() {
    let mut iso = Iso::new(&[Iso::record(b"D", 100, 2048, 2)]);
    for at in 100..2100 {
        iso.folder(at, &[Iso::record(b"D", at + 1, 2048, 2)]);
    }
    iso.folder(2100, &[]);
    assert_eq!(count(&iso.0), 2001);
}

/// Every folder is large and shares almost all of itself with the others.
#[test]
fn folders_that_share_their_content_end() {
    let records: Vec<_> =
        (0..40).map(|n| Iso::record(format!("D{n}").as_bytes(), 100 + n, 4 << 20, 2)).collect();
    let mut iso = Iso::new(&records);
    for at in 100..2100 {
        let inside = (0..40).map(|n| (n, 100 + (at * 41 + n * 37) % 2000));
        let inside: Vec<_> =
            inside.map(|(n, to)| Iso::record(format!("{n}").as_bytes(), to, 4 << 20, 2)).collect();
        iso.folder(at, &inside);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    fs::write(&path, &iso.0).unwrap();
    let _ = in_a_second(|| Archive::open(&path));
}

/// Writes these places of a huge file. The rest takes no room on the disk.
fn sparse(path: &Path, len: u64, places: &[(u64, &[u8])]) {
    let mut file = fs::File::create(path).unwrap();
    let made = Command::new("fsutil").args(["sparse", "setflag"]).arg(path).output().unwrap();
    assert!(made.status.success());
    file.set_len(len).unwrap();
    for (at, data) in places {
        file.seek(SeekFrom::Start(*at)).unwrap();
        file.write_all(data).unwrap();
    }
}

#[test]
fn images_and_files_over_4_gb() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    // The largest part there can be, and 1 GB more.
    let most = u32::MAX - 2047;
    let next = 30 + most / 2048;
    let iso = Iso::new(&[
        Iso::record(b"BIG.BIN;1", 30, most, 0x80),
        Iso::record(b"BIG.BIN;1", next, 1 << 30, 0),
    ]);
    sparse(&path, 6 << 30, &[(0, &iso.0)]);
    let archive = in_a_second(|| Archive::open(&path)).unwrap();
    assert_eq!(archive.entries()[0].file_size(), Some(u64::from(most) + (1 << 30)));
    assert_eq!(archive.entries().len(), 1);

    let iso = Iso::new(&[Iso::record(b"FAR.TXT;1", 2_700_000, 5, 0)]);
    sparse(&path, 6 << 30, &[(0, &iso.0), (2_700_000 * 2048, b"hello")]);
    let archive = Archive::open(&path).unwrap();
    let dest = dir.path().join("out");
    extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
    assert_eq!(fs::read(dest.join("FAR.TXT")).unwrap(), b"hello");
}

/// A UDF image whose parts can be anything.
struct Udf(Vec<u8>);

impl Udf {
    /// Where the blocks of the partition start.
    const START: u32 = 257;
    const FILE: u8 = 5;
    const DIR: u8 = 4;
    const LINK: u8 = 12;
    /// How the places of the data are written: 8 bytes for each, or the data itself.
    const SHORT: u16 = 0;
    const INSIDE: u16 = 3;

    /// The list of the root has to be in block 2.
    fn new(root: &[Vec<u8>]) -> Self {
        let mut udf = Self(vec![0; 300 * SECTOR]);
        for (at, id) in [(16, b"BEA01"), (17, b"NSR02"), (18, b"TEA01")] {
            udf.0[at * SECTOR + 1..][..5].copy_from_slice(id);
            udf.0[at * SECTOR + 6] = 1;
        }
        let mut anchor = vec![0; 496];
        for at in [0, 8] {
            anchor[at..at + 4].copy_from_slice(&(16 * 2048u32).to_le_bytes());
            anchor[at + 4..at + 8].copy_from_slice(&32u32.to_le_bytes());
        }
        udf.sector(256, 2, &anchor);
        let mut partition = vec![0; 496];
        partition[172..176].copy_from_slice(&Self::START.to_le_bytes());
        partition[176..180].copy_from_slice(&100_000u32.to_le_bytes());
        udf.sector(32, 5, &partition);
        let mut volume = vec![0; 430];
        volume[196..200].copy_from_slice(&2048u32.to_le_bytes());
        volume[232..236].copy_from_slice(&2048u32.to_le_bytes());
        volume[248..252].copy_from_slice(&6u32.to_le_bytes());
        volume[252..256].copy_from_slice(&1u32.to_le_bytes());
        volume[424..430].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
        udf.sector(33, 6, &volume);
        udf.sector(34, 8, &[0; 496]);
        let mut set = vec![0; 496];
        set[384..392].copy_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        udf.block(0, 256, &set);
        udf.folder(1, 2, root);
        udf
    }

    fn tagged(id: u16, at: u32, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 16];
        out[..2].copy_from_slice(&id.to_le_bytes());
        out[2] = 2;
        out[8..10].copy_from_slice(&crc16(body).to_le_bytes());
        out[10..12].copy_from_slice(&(body.len() as u16).to_le_bytes());
        out[12..16].copy_from_slice(&at.to_le_bytes());
        out[4] = out.iter().fold(0, |sum: u8, &byte| sum.wrapping_add(byte));
        out.extend(body);
        out
    }

    fn sector(&mut self, at: u32, id: u16, body: &[u8]) {
        self.data_at(at, &Self::tagged(id, at, body));
    }

    fn block(&mut self, at: u32, id: u16, body: &[u8]) -> &mut Self {
        self.data(at, &Self::tagged(id, at, body))
    }

    fn data(&mut self, block: u32, data: &[u8]) -> &mut Self {
        self.data_at(Self::START + block, data);
        self
    }

    fn data_at(&mut self, sector: u32, data: &[u8]) {
        let at = sector as usize * SECTOR;
        self.0.resize(self.0.len().max(at + data.len().next_multiple_of(SECTOR)), 0);
        self.0[at..at + data.len()].copy_from_slice(data);
    }

    /// `places` are what follows after the header.
    fn entry(&mut self, at: u32, kind: u8, size: u64, how: u16, places: &[u8]) -> &mut Self {
        let mut body = vec![0; 160];
        body[4..6].copy_from_slice(&4u16.to_le_bytes());
        body[11] = kind;
        body[18..20].copy_from_slice(&how.to_le_bytes());
        body[40..48].copy_from_slice(&size.to_le_bytes());
        // 2021-03-04 06:06:08 in a time zone that is one hour ahead.
        body[68..80].copy_from_slice(&[60, 0x10, 0xe5, 7, 3, 4, 6, 6, 8, 0, 0, 0]);
        body[156..160].copy_from_slice(&(places.len() as u32).to_le_bytes());
        body.extend(places);
        self.block(at, 261, &body)
    }

    /// The upper two bits of the length say: 0 for data, 1 and 2 for only zeros, 3 for the
    /// block where the places go on.
    fn place(len: u32, block: u32) -> Vec<u8> {
        [len.to_le_bytes(), block.to_le_bytes()].concat()
    }

    fn folder(&mut self, at: u32, list_at: u32, names: &[Vec<u8>]) -> &mut Self {
        let list = names.concat();
        let len = list.len() as u32;
        self.data(list_at, &list);
        self.entry(at, Self::DIR, len.into(), Self::SHORT, &Self::place(len, list_at))
    }

    /// `flags` are 1 for hidden, 2 for a folder and 4 for deleted.
    fn name(name: &str, at: u32, flags: u8) -> Vec<u8> {
        let mut body = vec![0; 22];
        body[0] = 1;
        body[2] = flags;
        body[3] = name.len() as u8 + 1;
        body[4..8].copy_from_slice(&2048u32.to_le_bytes());
        body[8..12].copy_from_slice(&at.to_le_bytes());
        body.push(8);
        body.extend(name.as_bytes());
        body.resize((body.len() + 16).next_multiple_of(4) - 16, 0);
        Self::tagged(257, 0, &body)
    }
}

fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| {
            if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 }
        })
    })
}

#[test]
fn everything_that_udf_can_hold() {
    let data = noise("udf", 3 * SECTOR);
    let mut udf = Udf::new(&[
        Udf::name("places", 10, 0),
        Udf::name("inside", 11, 0),
        Udf::name("deleted", 11, 4),
        Udf::name("hidden", 11, 1),
        Udf::name("link", 12, 0),
        Udf::name("folder", 13, 2),
        Udf::name("pipe", 14, 0),
    ]);
    // Data, zeros of both kinds, and a last part that is listed somewhere else.
    let zeros = [Udf::place(1 << 30 | 2048, 0), Udf::place(2 << 30 | 2048, 7)].concat();
    let places = [Udf::place(4096, 30), zeros, Udf::place(3 << 30 | 2048, 20)].concat();
    udf.entry(10, Udf::FILE, 8292, Udf::SHORT, &places);
    let more = [&[0; 4][..], &8u32.to_le_bytes(), &Udf::place(100, 40)].concat();
    udf.block(20, 258, &more).data(30, &data[..4096]).data(40, &data[4096..4196]);
    udf.entry(11, Udf::FILE, 5, Udf::INSIDE, b"hello");
    let target = [&[3, 0, 0, 0][..], &[5, 6, 0, 0, 8], b"other"].concat();
    udf.entry(12, Udf::LINK, target.len() as u64, Udf::INSIDE, &target);
    udf.folder(13, 50, &[Udf::name("x", 11, 0)]);
    udf.entry(14, 9, 0, Udf::SHORT, &[]);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    fs::write(&path, &udf.0).unwrap();
    let archive = Archive::open(&path).unwrap();
    let mut entries = archive.entries().iter();
    let link = entries.clone().find(|entry| entry.path == "link").unwrap();
    assert_eq!(link.kind, EntryKind::Link { target: "../other".into(), is_dir: false });
    assert!(entries.clone().all(|entry| entry.hidden == (entry.path == "hidden")));
    assert!(entries.all(|entry| entry.modified_ns == SMALL_TREE_DATE.as_nanos() as i64));
    assert_eq!(archive.left_out().len(), 1);
    assert_eq!(archive.left_out()[0].path, Path::new("pipe"));

    let (files, _) = extracted(&udf.0).unwrap();
    let wanted = [&data[..4096], &[0; 4096], &data[4096..4196]].concat();
    assert!(files["places"] == wanted);
    assert_eq!([&files["inside"], &files["hidden"], &files["folder/x"]], [b"hello"; 3]);
    assert!(!files.contains_key("deleted"));
}

#[test]
fn udf_with_sizes_and_circles_that_make_no_sense() {
    let mut udf = Udf::new(&[
        Udf::name("huge", 10, 0),
        Udf::name("short", 11, 0),
        Udf::name("circle", 12, 0),
        Udf::name("self", 1, 2),
        Udf::name("outside", 13, 0),
        Udf::name("nowhere", 90_000, 0),
        Udf::name("inside", 14, 0),
        Udf::name("good", 15, 0),
        Udf::name("zeros", 16, 0),
    ]);
    udf.entry(10, Udf::FILE, 1 << 63, Udf::SHORT, &Udf::place(2048, 30));
    udf.entry(11, Udf::FILE, 4096, Udf::SHORT, &Udf::place(2048, 30));
    udf.entry(12, Udf::FILE, 1 << 40, Udf::SHORT, &Udf::place(3 << 30 | 2048, 20));
    udf.block(
        20,
        258,
        &[&[0; 4][..], &8u32.to_le_bytes(), &Udf::place(3 << 30 | 2048, 20)].concat(),
    );
    udf.entry(13, Udf::FILE, 2048, Udf::SHORT, &Udf::place(2048, 80_000));
    udf.entry(14, Udf::FILE, 5000, Udf::INSIDE, b"hello");
    udf.entry(15, Udf::FILE, 5, Udf::INSIDE, b"hello");
    // Where nothing is, it doesn't matter where that is.
    udf.entry(16, Udf::FILE, 0, Udf::SHORT, &Udf::place(0, 80_000));
    let (files, skipped) = in_a_second(|| extracted(&udf.0)).unwrap();
    assert_eq!(names(&files), ["good", "self/", "zeros"]);
    let mut skipped: Vec<_> = skipped.iter().map(|item| item.path.to_str().unwrap()).collect();
    skipped.sort_unstable();
    assert_eq!(skipped, ["circle", "huge", "inside", "nowhere", "outside", "self", "short"]);
}

#[test]
fn udf_folders_can_be_very_deep() {
    let mut udf = Udf::new(&[Udf::name("d", 100, 2)]);
    for n in 0..2000 {
        udf.folder(100 + 2 * n, 101 + 2 * n, &[Udf::name("d", 102 + 2 * n, 2)]);
    }
    udf.folder(4100, 4101, &[]);
    assert_eq!(count(&udf.0), 2001);
}

/// Every list has a checksum, so a changed one isn't believed.
#[test]
fn damage_in_the_lists_of_udf_is_noticed() {
    let good = image("imapi-udf102");
    let mut damaged = good.clone();
    let name = b"\x08notes.txt";
    let places: Vec<_> = (0..good.len()).filter(|&at| good[at..].starts_with(name)).collect();
    let places = if places.is_empty() {
        let name = [&[16][..], &wide("notes.txt")].concat();
        (0..good.len()).filter(|&at| good[at..].starts_with(&name)).collect()
    } else {
        places
    };
    places.iter().for_each(|&at| damaged[at + 2] ^= 1);
    assert!(!places.is_empty());
    match extracted(&damaged) {
        Err(Error::Damaged(_)) => {}
        Ok((files, skipped)) => {
            assert!(!skipped.is_empty());
            assert!(
                files.keys().all(|name| small_tree().keys().any(|good| good.starts_with(name)))
            );
        }
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_cut_image_gives_what_it_can() {
    for name in ["windows", "imapi-udf102"] {
        let whole = image(name);
        let mut found = 0;
        for tenths in 1..10 {
            match extracted(&whole[..whole.len() * tenths / 10]) {
                Err(Error::Damaged(_) | Error::NotAnArchive) => {}
                Err(e) => panic!("{name}: {e}"),
                Ok((files, _)) => {
                    let mut files = files.iter().filter(|(name, _)| !name.ends_with('/'));
                    assert!(files.all(|(name, data)| small_tree()[name] == *data));
                    found += 1;
                }
            }
        }
        assert!(found > 0, "{name}");
    }
}

/// Makes the samples again. Needs Windows' own `tar` and IMAPI, its part for burning discs.
#[test]
#[ignore = "changes the samples"]
fn make_samples() {
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    write_small_tree(&tree);
    let keep = |name: &str, image: &Path| {
        let options = lzma_rust2::XzOptions::with_preset(9);
        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
        xz.write_all(&fs::read(image).unwrap()).unwrap();
        fs::write(fixtures().join(format!("{name}.iso.xz")), xz.finish().unwrap()).unwrap();
    };
    let mut links = Tar::default();
    links.file("target.txt", b"target").add("folder/", b'5', "", b"");
    links.add("link", b'2', "target.txt", b"").add("folder/up", b'2', "../target.txt", b"");
    links.add("to folder", b'2', "folder", b"").add("outside", b'2', "/etc/x", b"");
    let name = format!("long/{}.txt\0", "n".repeat(200));
    links.add("long/", b'5', "", b"");
    links.add("././@LongLink", b'L', "", name.as_bytes()).file("cut", b"long");
    links.add("././@LongLink", b'K', "", (long_target() + "\0").as_bytes());
    links.add("longlink", b'2', "cut", b"");
    let deep = deep_name();
    for (at, _) in deep.match_indices('/') {
        links.add(&deep[..=at], b'5', "", b"");
    }
    links.file(&deep, b"deep");
    fs::write(dir.path().join("links.tar"), links.end()).unwrap();
    let out = dir.path().join("out.iso");
    for (name, options, input) in [
        ("windows", "rockridge", "ALL"),
        ("windows-joliet", "!rockridge", "ALL"),
        ("windows-short", "!rockridge,!joliet", "ALL"),
        ("windows-ascii", "rockridge", "notes.txt"),
        ("windows-links", "rockridge", "@../links.tar"),
    ] {
        let mut command = Command::new(r"C:\Windows\System32\tar.exe");
        command.args(["--format", "iso9660", "--options", &format!("iso9660:{options}"), "-cf"]);
        command.arg(&out).current_dir(&tree);
        match input {
            "ALL" => command.args(listing(&tree)),
            input => command.arg(input),
        };
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        keep(name, &out);
    }
    for (name, systems, revision) in [
        ("imapi-joliet", "3", "258"),
        ("imapi-udf102", "4", "258"),
        ("imapi-udf250", "4", "592"),
        ("imapi-all", "7", "258"),
    ] {
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
        command.arg(fixtures().join("make.ps1")).arg(&tree).arg(&out).args([systems, revision]);
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        keep(name, &out);
    }
}

//! `.cab` and `.wim`, the archives of Windows itself.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::*;
use sha1::{Digest, Sha1};
use windows_sys::Win32::Storage::Compression::{
    COMPRESS_ALGORITHM_XPRESS_HUFF, COMPRESS_RAW, Compress, CreateCompressor,
};
use zipit_core::format::EntryKind;
use zipit_core::{Archive, Error, ExtractOptions, Kind, Skipped, extract, test_archive};
use zipit_testkit::{check_small_tree, noise, small_tree, write_small_tree};

type Files = BTreeMap<String, Vec<u8>>;

fn fixtures(folder: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(folder)
}

fn opened(name: &str, bytes: &[u8]) -> Result<Archive, Error> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    Archive::open(&path)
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

/// Something with jumps, as in a program. LZX changes them so that they get smaller.
fn program(len: usize) -> Vec<u8> {
    let noise = noise("program", len);
    let mut data = b"MZ".to_vec();
    for i in 0..len as u32 / 6 {
        data.push(0xe8);
        data.extend((0x20_0000u32.wrapping_sub(i * 6)).to_le_bytes());
        data.push(noise[i as usize]);
    }
    data
}

/// Sentences, with a few that come again after a long time.
fn text(len: usize) -> Vec<u8> {
    let noise = noise("text", len / 8 + 10);
    let mut text = Vec::new();
    for (i, two) in noise.windows(2).enumerate() {
        if two[0] == 7 && text.len() > 40_000 {
            let from = usize::from(two[1]) * (text.len() - 1000) / 256;
            text.extend_from_within(from..from + 900);
        }
        text.extend(format!("w{} ", u32::from(two[0]) * (i as u32 % 5 + 1)).bytes());
    }
    text.truncate(len);
    text
}

/// Runs Windows' own program for this type.
fn makecab(files: &Files, options: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let mut list = String::from(
        ".Set CabinetNameTemplate=a*.cab\r\n.Set DiskDirectoryTemplate=.\r\n.Set MaxDiskSize=0\r\n",
    );
    for option in options.split(' ').filter(|option| !option.is_empty()) {
        list += &format!(".Set {option}\r\n");
    }
    for (i, (name, data)) in files.iter().enumerate() {
        fs::write(dir.path().join(i.to_string()), data).unwrap();
        list += &format!("{i} \"{}\"\r\n", name.replace('/', "\\"));
    }
    // It wants the encoding from before Unicode.
    let list: Vec<u8> = list.chars().map(|letter| u32::from(letter) as u8).collect();
    fs::write(dir.path().join("list.ddf"), list).unwrap();
    let output =
        Command::new("makecab").args(["/F", "list.ddf"]).current_dir(dir.path()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    fs::read(dir.path().join("a1.cab")).unwrap()
}

const STORED: &str = "Compress=off";
const MSZIP: &str = "CompressionType=MSZIP";
const LZX_15: &str = "CompressionType=LZX CompressionMemory=15";
const LZX_21: &str = "CompressionType=LZX CompressionMemory=21";

fn cab_files() -> Files {
    let files = [
        ("notes.txt", small_tree()["notes.txt"].clone()),
        ("empty", vec![]),
        ("folder/käse.txt", b"cheese".to_vec()),
        ("folder/noise.bin", noise("cab", 100_001)),
        ("folder/program.exe", program(300_000)),
        ("text.txt", text(3_000_000)),
        ("z.bin", vec![0; 70_000]),
    ];
    files.into_iter().map(|(name, data)| (name.to_owned(), data)).collect()
}

#[test]
fn cabinets_with_every_method() {
    let files = cab_files();
    std::thread::scope(|scope| {
        let files = &files;
        for method in [STORED, MSZIP, LZX_15, LZX_21, "CompressionType=LZX CompressionMemory=18"] {
            scope.spawn(move || {
                let (mut found, skipped) = extracted("a.cab", &makecab(files, method)).unwrap();
                assert!(skipped.is_empty(), "{method}: {skipped:?}");
                assert!(found.remove("folder/").is_some());
                assert!(found.keys().eq(files.keys()), "{method}: {:?}", found.keys());
                for (name, data) in files {
                    assert!(found[name] == *data, "{method}: {name}");
                }
            });
        }
    });
}

#[test]
fn a_cabinet_with_many_files_is_read_once() {
    let whole = text(12_000_000);
    let files: Files = whole
        .chunks(24_000)
        .enumerate()
        .map(|(i, data)| (format!("{i:03}.txt"), data.to_vec()))
        .collect();
    assert_eq!(files.len(), 500);
    let cab = makecab(&files, "CompressionType=LZX CompressionMemory=21 FolderSizeThreshold=0");
    let start = Instant::now();
    let (found, _) = extracted("a.cab", &cab).unwrap();
    assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
    assert!(found == files);
}

#[test]
fn dates_and_flags_in_a_cabinet() {
    let mut cab = fs::read(fixtures("cab").join("mszip.cab")).unwrap();
    let archive = opened("a.cab", &cab).unwrap();
    assert_eq!(archive.kind(), Kind::Cab);
    assert!(archive.entries().iter().all(|entry| !entry.readonly && !entry.hidden));
    // The first file: 2021-03-04 05:06:08, read-only and hidden, with its name in UTF-8.
    let at = 44 + 10;
    assert_eq!((cab[26], cab[16]), (1, 44), "it has one folder, and then the files");
    cab[at..at + 6].copy_from_slice(&[0x64, 0x52, 0xc4, 0x28, 0x83, 0]);
    cab[at + 6..at + 8].copy_from_slice("ä".as_bytes());
    let archive = opened("a.cab", &cab).unwrap();
    let entry = &archive.entries()[0];
    assert!(entry.readonly && entry.hidden && entry.path.starts_with('ä'), "{entry:?}");
    let local = zipit_core::NO_DATE;
    assert_ne!(entry.modified_ns, local);
    // The time zone of this PC is at most 14 hours away from UTC.
    let off = entry.modified_ns / 1_000_000_000 - zipit_testkit::SMALL_TREE_DATE.as_secs() as i64;
    assert!(off.abs() <= 14 * 3600 && off % 900 == 0, "{off}");
}

#[test]
fn cabinets_that_cant_be_read_say_so() {
    let good = fs::read(fixtures("cab").join("mszip.cab")).unwrap();
    // Quantum, and a cabinet that goes on in another one.
    let mut quantum = good.clone();
    quantum[36 + 6..36 + 8].copy_from_slice(&[0x72, 0x07]);
    let (files, skipped) = extracted("a.cab", &quantum).unwrap();
    assert!(files.keys().eq(["folder/"]) && !skipped.is_empty(), "{:?}", files.keys());
    assert!(skipped[0].reason.contains("can't read"), "{skipped:?}");
    let files = Files::from([("a.bin".to_owned(), noise("set", 600_000))]);
    let mut set = makecab(&files, "Compress=off MaxDiskSize=409600");
    assert!(matches!(opened("a.cab", &set), Err(Error::NotSupported(_))));
    // Damage in the middle, and a cut one.
    set = makecab(&cab_files(), MSZIP);
    let middle = set.len() / 2;
    set[middle] ^= 1;
    let (files, skipped) = extracted("a.cab", &set).unwrap();
    assert!(!skipped.is_empty());
    assert!(files.iter().all(|(name, data)| name == "folder/" || cab_files()[name] == *data));
    let (files, skipped) = extracted("a.cab", &set[..middle]).unwrap();
    assert!(files.contains_key("notes.txt") && !skipped.is_empty());
}

/// Compresses a block of up to 64 KB, or returns it as it is if that isn't smaller.
fn xpress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; data.len() + 1000];
    let mut len = 0;
    // SAFETY: the buffers are valid for the lengths given.
    let done = unsafe {
        let mut compressor = std::mem::zeroed();
        let method = COMPRESS_ALGORITHM_XPRESS_HUFF | COMPRESS_RAW;
        assert_ne!(CreateCompressor(method, std::ptr::null(), &mut compressor), 0);
        let (from, to) = (data.as_ptr().cast(), out.as_mut_ptr().cast());
        Compress(compressor, from, data.len(), to, out.len(), &mut len)
    };
    if done == 0 || len >= data.len() { data.to_vec() } else { out[..len].to_vec() }
}

type Method = Option<fn(&[u8]) -> Vec<u8>>;

const CHUNK: usize = 32 << 10;

/// Writes images as Windows does. Each has a list of files and what it refers to.
struct Wim {
    bytes: Vec<u8>,
    /// Each resource, as it is in the table.
    table: Vec<u8>,
    method: Method,
    images: u32,
}

impl Wim {
    fn new(method: Method) -> Self {
        Self { bytes: vec![0; 208], table: vec![], method, images: 0 }
    }

    /// Returns its hash.
    fn add(&mut self, data: &[u8], flags: u8) -> [u8; 20] {
        let hash = Sha1::digest(data).into();
        let mut packed = data.to_vec();
        let mut flags = flags;
        if let Some(method) = self.method {
            let chunks: Vec<_> = data.chunks(CHUNK).map(method).collect();
            let mut ends = 0u32;
            let starts = chunks.iter().map(|chunk| {
                ends += chunk.len() as u32;
                ends.to_le_bytes()
            });
            let mut table: Vec<u8> = starts.collect::<Vec<_>>().concat();
            table.truncate(table.len().saturating_sub(4));
            packed = [table, chunks.concat()].concat();
            flags |= 4;
        }
        let at = self.bytes.len() as u64;
        self.bytes.extend(&packed);
        self.table.extend(resource(packed.len(), flags, at, data.len()));
        self.table.extend([1, 0, 1, 0, 0, 0]);
        self.table.extend(hash);
        hash
    }

    fn image(&mut self, list: &[u8]) -> &mut Self {
        self.add(list, 2);
        self.images += 1;
        self
    }

    fn end(&self) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        bytes[..8].copy_from_slice(b"MSWIM\0\0\0");
        let flags: u32 = if self.method.is_some() { 0x2_0002 } else { 0 };
        let numbers = [208, 0x10d00, flags, if flags > 0 { CHUNK as u32 } else { 0 }];
        for (at, number) in (8..).step_by(4).zip(numbers) {
            bytes[at..at + 4].copy_from_slice(&number.to_le_bytes());
        }
        bytes[40..44].copy_from_slice(&[1, 0, 1, 0]);
        bytes[44..48].copy_from_slice(&self.images.to_le_bytes());
        let table = resource(self.table.len(), 0, bytes.len() as u64, self.table.len());
        bytes[48..72].copy_from_slice(&table);
        bytes.extend(&self.table);
        bytes
    }
}

fn resource(packed: usize, flags: u8, at: u64, size: usize) -> Vec<u8> {
    let mut header = (packed as u64).to_le_bytes();
    header[7] = flags;
    [header, at.to_le_bytes(), (size as u64).to_le_bytes()].concat()
}

const DIR: u32 = 0x10;

/// One line in the list of a folder. `inside` is where the list of this folder is.
fn line(name: &str, attributes: u32, inside: u64, hash: [u8; 20]) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut line = vec![0; 102];
    line[8..12].copy_from_slice(&attributes.to_le_bytes());
    line[12..16].fill(0xff);
    line[16..24].copy_from_slice(&inside.to_le_bytes());
    // 2021-03-04 05:06:08
    line[56..64].copy_from_slice(&132_593_079_680_000_000u64.to_le_bytes());
    line[64..84].copy_from_slice(&hash);
    line[100..102].copy_from_slice(&(name.len() as u16).to_le_bytes());
    line.extend(&name);
    if !name.is_empty() {
        line.extend([0, 0]);
    }
    let len = line.len() as u64;
    line[..8].copy_from_slice(&len.to_le_bytes());
    line.resize(line.len().next_multiple_of(8), 0);
    line
}

/// Where the list of the root is.
const ROOT: u64 = 8 + 104 + 8;

/// The list of an image, with nothing about security.
fn metadata(root: &[Vec<u8>], more: &[u8]) -> Vec<u8> {
    let start = [8, 0, 0, 0, 0, 0, 0, 0];
    [&start[..], &line("", DIR, ROOT, [0; 20]), &[0; 8], &root.concat(), &[0; 8], more].concat()
}

#[test]
fn wim_files_of_other_programs() {
    let samples = listing(&fixtures("wim"));
    assert!(!samples.is_empty());
    for name in samples {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::open(&fixtures("wim").join(&name)).unwrap();
        assert_eq!(archive.kind(), Kind::Wim);
        assert!(test_archive(&archive, &()).unwrap().is_empty(), "{name}");
        let report = extract(&archive, dir.path(), &ExtractOptions::default(), &()).unwrap();
        assert!(report.skipped.is_empty(), "{name}: {:?}", report.skipped);
        check_small_tree(dir.path(), Duration::from_secs(1))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn a_wim_with_xpress() {
    let files = [text(500_000), program(200_000), noise("wim", 40_000), vec![0; 100_000], vec![1]];
    for method in [None, Some(xpress as fn(&[u8]) -> Vec<u8>)] {
        let mut wim = Wim::new(method);
        let lines: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(i, data)| line(&format!("{i}.bin"), 0x20, 0, wim.add(data, 0)))
            .collect();
        let bytes = wim.image(&metadata(&lines, &[])).end();
        if method.is_some() {
            assert!(bytes.len() < 500_000, "{}", bytes.len());
        }
        let (found, skipped) = extracted("a.wim", &bytes).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(found.values().eq(&files));
        // Damage in one file is noticed, and the others are still good.
        let mut damaged = bytes.clone();
        damaged[208 + 2000] ^= 0x40;
        let (found, skipped) = extracted("a.wim", &damaged).unwrap();
        assert_eq!((found.len(), skipped.len()), (4, 1), "{skipped:?}");
        assert_eq!(skipped[0].path, Path::new("0.bin"));
    }
}

#[test]
fn several_images_are_folders() {
    let mut wim = Wim::new(None);
    let (one, two) = (wim.add(b"one", 0), wim.add(b"two", 0));
    wim.image(&metadata(&[line("a.txt", 0, 0, one), line("b.txt", 0, 0, two)], &[]));
    wim.image(&metadata(&[line("a.txt", 0, 0, two)], &[]));
    let (files, skipped) = extracted("a.wim", &wim.end()).unwrap();
    assert!(skipped.is_empty(), "{skipped:?}");
    let files: Vec<_> = files.iter().map(|(name, data)| (&name[..], &data[..])).collect();
    let wanted: [(&str, &[u8]); 5] =
        [("1/", b""), ("1/a.txt", b"one"), ("1/b.txt", b"two"), ("2/", b""), ("2/a.txt", b"two")];
    assert_eq!(files, wanted);
}

#[test]
fn flags_links_and_other_streams_in_a_wim() {
    // What a symbolic link consists of: places and lengths of two names, and flags.
    let target: Vec<u8> = "..\\a.txt".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let link = [&[0, 0, 16, 0, 0, 0, 16, 0, 1, 0, 0, 0][..], &target].concat();
    let mut wim = Wim::new(None);
    let (link, data, other) = (wim.add(&link, 0), wim.add(b"data", 0), wim.add(b"other", 0));
    let mut link = line("link", 0x400, 0, link);
    link[88..92].copy_from_slice(&0xa000_000c_u32.to_le_bytes());
    let mut unknown = line("special", 0x400, 0, data);
    unknown[88..92].copy_from_slice(&0x8000_0017_u32.to_le_bytes());
    // The content comes after a stream with a name, like the mark of files from the internet.
    let stream = |name: &str, hash: [u8; 20]| {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut stream = vec![0; 38];
        stream[16..36].copy_from_slice(&hash);
        stream[36..38].copy_from_slice(&(name.len() as u16).to_le_bytes());
        stream.extend(name);
        stream.resize(stream.len().next_multiple_of(8), 0);
        let len = stream.len() as u64;
        stream[..8].copy_from_slice(&len.to_le_bytes());
        stream
    };
    let mut streams = line("streams", 3, 0, [0; 20]);
    streams[96..98].copy_from_slice(&2u16.to_le_bytes());
    streams.extend([stream("Zone.Identifier", other), stream("", data)].concat());
    let lines =
        [link, streams, unknown, line("missing", 0, 0, [9; 20]), line("empty", 0, 0, [0; 20])];
    let archive = opened("a.wim", &wim.image(&metadata(&lines, &[])).end()).unwrap();
    let entry = |name: &str| archive.entries().iter().find(|entry| entry.path == name).unwrap();
    let kind = EntryKind::Link { target: "..\\a.txt".into(), is_dir: false };
    assert_eq!(entry("link").kind, kind);
    assert!(entry("streams").readonly && entry("streams").hidden);
    assert_eq!(entry("streams").file_size(), Some(4));
    assert_eq!(entry("empty").file_size(), Some(0));
    let date = zipit_testkit::SMALL_TREE_DATE.as_nanos() as i64;
    assert!(archive.entries().iter().all(|entry| entry.modified_ns == date));
    let mut left_out: Vec<_> = archive.left_out().iter().map(|item| item.path.clone()).collect();
    left_out.sort();
    assert_eq!(left_out, [Path::new("missing"), Path::new("special")]);
}

#[test]
fn wim_files_that_make_no_sense_end() {
    let mut wim = Wim::new(None);
    let data = wim.add(b"data", 0);
    // A folder that contains itself, one that is nowhere, and a good file.
    let lines = [line("self", DIR, ROOT, [0; 20]), line("far", DIR, 1 << 60, [0; 20])];
    let bytes = wim.image(&metadata(&[&lines[..], &[line("a", 0, 0, data)]].concat(), &[])).end();
    let start = Instant::now();
    let (files, skipped) = extracted("a.wim", &bytes).unwrap();
    assert!(files.keys().eq(["a", "far/", "self/"]), "{:?}", files.keys());
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    // Sizes that can't be, in the table and in the header.
    for (at, name) in [(48, "table"), (64, "size of the table"), (56, "place")] {
        let mut wrong = bytes.clone();
        wrong[at + 5] = 0x7f;
        let result = extracted("a.wim", &wrong);
        assert!(matches!(result, Err(Error::Damaged(_))), "{name}: {result:?}");
    }
    // Every folder contains all others.
    let step = line("f000", DIR, 0, [0; 20]).len() as u64;
    let count = 300;
    let list = |_| (0..count).map(|n| line(&format!("f{n:03}"), DIR, ROOT + n % 7 * step, [0; 20]));
    let all: Vec<_> = list(0).collect();
    let mut wim = Wim::new(None);
    let bytes = wim.image(&metadata(&all, &[])).end();
    let _ = opened("a.wim", &bytes);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[test]
fn a_solid_wim_says_that_it_cant_be_read() {
    let mut wim = Wim::new(None).image(&metadata(&[], &[])).end();
    wim[12..16].copy_from_slice(&0xe00u32.to_le_bytes());
    wim[16..20].copy_from_slice(&0x8_0002u32.to_le_bytes());
    assert!(matches!(opened("a.esd", &wim), Err(Error::NotSupported(_))));
    // One of several parts.
    let mut wim = Wim::new(None).image(&metadata(&[], &[])).end();
    wim[42] = 3;
    assert!(matches!(opened("a.swm", &wim), Err(Error::NotSupported(_))));
}

/// Makes the samples again that need no administrator.
#[test]
#[ignore = "changes the samples"]
fn make_samples() {
    let mut files = cab_files();
    files.insert("text.txt".into(), text(50_000));
    files.insert("folder/program.exe".into(), program(20_000));
    files.insert("folder/noise.bin".into(), noise("cab", 3000));
    let options = [("stored", STORED), ("mszip", MSZIP), ("lzx15", LZX_15), ("lzx21", LZX_21)];
    for (name, options) in options {
        fs::write(fixtures("cab").join(format!("{name}.cab")), makecab(&files, options)).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    write_small_tree(dir.path());
    let out = fixtures("wim").join("nanazip.wim");
    let _ = fs::remove_file(&out);
    let mut command = Command::new("7z");
    command.args(["a", "-twim"]).arg(&out).args(listing(dir.path())).current_dir(dir.path());
    assert!(command.output().unwrap().status.success());
}

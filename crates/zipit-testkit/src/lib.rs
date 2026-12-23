//! Sample folders for tests, and an exact comparison of two folders.
//!
//! Helpers panic on failure: they only run in tests and benchmarks.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const READONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Random digits and letters. They shrink to half, but slowly: Max needs seconds for 20 MB.
pub fn hex_noise(seed: &str, len: usize) -> Vec<u8> {
    let digit = |half: u8| b"0123456789abcdef"[usize::from(half)];
    noise(seed, len / 2).iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]).collect()
}

/// Bytes that don't compress, always the same for the same seed.
pub fn noise(seed: &str, len: usize) -> Vec<u8> {
    let mut data = vec![0; len];
    blake3::Hasher::new().update(seed.as_bytes()).finalize_xof().fill(&mut data);
    data
}

/// Sets the date of a file or folder, even a read-only one.
pub fn set_modified(path: &Path, date: SystemTime) {
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .and_then(|f| f.set_modified(date))
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

/// Makes a folder that leads to another one. Needs no special permission, unlike a
/// symbolic link.
pub fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([link, target])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// Makes every file writable again, so the folder can be deleted.
#[allow(clippy::permissions_set_readonly_false)]
pub fn clear_readonly(root: &Path) {
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.unwrap();
        let mut permissions = fs::symlink_metadata(entry.path()).unwrap().permissions();
        if entry.file_type().is_file() && permissions.readonly() {
            permissions.set_readonly(false);
            fs::set_permissions(entry.path(), permissions).unwrap();
        }
    }
}

/// Fills `root` with about 80 MB of awkward cases: empty, tiny, huge, repeated and
/// shifted files, long and non-English names, flags and old dates.
pub fn sample_tree(root: &Path) {
    const BIG: usize = 20_000_000;
    let write = |name: &str, data: &[u8]| {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    };
    fs::create_dir_all(root.join("empty folder")).unwrap();
    write("empty", b"");
    write("one byte", b"1");
    for i in 0..500 {
        write(&format!("tiny/{i:03}.txt"), format!("tiny file number {i}\n").as_bytes());
    }
    let big = noise("big", BIG);
    write("big/noise.bin", &big);
    write("big/copy of noise.bin", &big);
    let mut shifted = big;
    shifted.splice(1000..1000, [42; 100]);
    write("big/shifted.bin", &shifted);
    let repeated: Vec<u8> =
        b"level_01/texture_wall.dds;".iter().copied().cycle().take(BIG).collect();
    write("big/repeated.dat", &repeated);
    write("日本語/ünï.txt", "日本語".as_bytes());
    write(
        &format!("{}deep.txt", "a rather long folder name to go past the limit/".repeat(7)),
        b"deep",
    );

    let old = write("old.txt", b"old");
    set_modified(&old, SystemTime::UNIX_EPOCH + Duration::from_secs(981_158_400)); // 2001-02-03
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .attributes(HIDDEN)
        .open(root.join("hidden.txt"))
        .unwrap();
    let locked = write("readonly.txt", b"read only");
    let mut permissions = fs::metadata(&locked).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&locked, permissions).unwrap();
}

/// About 60 KB for archives made by other programs. Names that end with `/` are empty
/// folders.
pub fn small_tree() -> BTreeMap<String, Vec<u8>> {
    let text = |n: u32| format!("line {n} of a text that is easy to compress\r\n");
    let text: String = (0..1200).map(text).collect();
    let files = [
        ("notes.txt", text.into_bytes()),
        ("empty", Vec::new()),
        ("empty folder/", Vec::new()),
        ("folder/noise.bin", noise("small tree", 3000)),
        ("folder/deeper/ünï.txt", "grüße".into()),
        ("日本語.txt", "こんにちは".into()),
    ];
    files.into_iter().map(|(name, data)| (name.to_owned(), data)).collect()
}

/// The date of everything in [`small_tree`]: 2021-03-04 05:06:08 UTC.
pub const SMALL_TREE_DATE: Duration = Duration::from_secs(1_614_834_368);

/// Writes [`small_tree`] into `root`.
pub fn write_small_tree(root: &Path) {
    for (name, data) in small_tree() {
        let path = root.join(&name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if name.ends_with('/') {
            fs::create_dir(path).unwrap();
        } else {
            fs::write(path, data).unwrap();
        }
    }
    for item in walkdir::WalkDir::new(root).contents_first(true) {
        set_modified(item.unwrap().path(), SystemTime::UNIX_EPOCH + SMALL_TREE_DATE);
    }
}

/// Checks that `root` holds exactly [`small_tree`], with its dates within `tolerance`.
pub fn check_small_tree(root: &Path, tolerance: Duration) -> Result<(), String> {
    let mut left = small_tree();
    for item in walkdir::WalkDir::new(root).min_depth(1).sort_by_file_name() {
        let item = item.map_err(|e| e.to_string())?;
        let name = item.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
        let meta = item.metadata().map_err(|e| e.to_string())?;
        let date = meta.modified().unwrap();
        let wanted = SystemTime::UNIX_EPOCH + SMALL_TREE_DATE;
        let off = date.duration_since(wanted).unwrap_or_else(|e| e.duration());
        if off > tolerance {
            return Err(format!("{name} is dated {off:?} off"));
        }
        if meta.is_dir() {
            if !left.keys().any(|file| file.starts_with(&format!("{name}/"))) {
                return Err(format!("extra folder: {name}"));
            }
            left.remove(&format!("{name}/"));
        } else {
            let data = left.remove(&name).ok_or(format!("extra file: {name}"))?;
            if fs::read(item.path()).unwrap() != data {
                return Err(format!("different content: {name}"));
            }
        }
    }
    if left.is_empty() { Ok(()) } else { Err(format!("missing: {:?}", left.keys())) }
}

/// Checks that two folders hold the same names, bytes, dates and flags.
///
/// Dates may differ by 100 ns, the precision Windows keeps. The date of the
/// top folder itself is not compared.
pub fn compare_trees(a: &Path, b: &Path) -> Result<(), String> {
    let (in_a, in_b) = (list(a)?, list(b)?);
    let mut problems = Vec::new();
    for (name, one) in &in_a {
        match in_b.get(name) {
            None => problems.push(format!("missing: {}", name.display())),
            Some(two) => {
                if let Some(what) = difference(one, two) {
                    problems.push(format!("different {what}: {}", name.display()));
                }
            }
        }
    }
    problems.extend(
        in_b.keys().filter(|n| !in_a.contains_key(*n)).map(|n| format!("extra: {}", n.display())),
    );
    if problems.is_empty() {
        return Ok(());
    }
    let total = problems.len();
    problems.truncate(10);
    Err(format!("{total} differences:\n{}", problems.join("\n")))
}

fn list(root: &Path) -> Result<BTreeMap<PathBuf, walkdir::DirEntry>, String> {
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.path().strip_prefix(root).map_err(|e| e.to_string())?.to_path_buf();
            Ok((name, entry))
        })
        .collect()
}

fn difference(a: &walkdir::DirEntry, b: &walkdir::DirEntry) -> Option<&'static str> {
    if a.file_type() != b.file_type() {
        return Some("type");
    }
    if a.path_is_symlink() {
        return (fs::read_link(a.path()).ok() != fs::read_link(b.path()).ok()).then_some("link");
    }
    let (Ok(meta_a), Ok(meta_b)) = (fs::metadata(a.path()), fs::metadata(b.path())) else {
        return Some("access");
    };
    let flags = |m: &fs::Metadata| m.file_attributes() & (READONLY | HIDDEN);
    if flags(&meta_a) != flags(&meta_b) {
        return Some("flags");
    }
    let (date_a, date_b) = (meta_a.modified().ok()?, meta_b.modified().ok()?);
    let apart = date_a.duration_since(date_b).or_else(|_| date_b.duration_since(date_a));
    if apart.is_ok_and(|d| d > Duration::from_nanos(100)) {
        return Some("date");
    }
    if a.file_type().is_file()
        && (meta_a.len() != meta_b.len() || !same_bytes(a.path(), b.path()).unwrap_or(false))
    {
        return Some("content");
    }
    None
}

fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (BufReader::new(File::open(a)?), BufReader::new(File::open(b)?));
    let (mut chunk_a, mut chunk_b) = (Vec::new(), Vec::new());
    loop {
        chunk_a.clear();
        chunk_b.clear();
        a.by_ref().take(1 << 20).read_to_end(&mut chunk_a)?;
        b.by_ref().take(1 << 20).read_to_end(&mut chunk_b)?;
        if chunk_a != chunk_b {
            return Ok(false);
        }
        if chunk_a.is_empty() {
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn small(root: &Path) {
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/a.txt"), "hello").unwrap();
        for p in [root.join("sub/a.txt"), root.join("sub")] {
            set_modified(&p, SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000));
        }
    }

    #[test]
    fn equal_folders_match_and_every_difference_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        small(&a);
        small(&b);
        assert_eq!(compare_trees(&a, &b), Ok(()));

        let file = b.join("sub/a.txt");
        let changes: [(&str, &dyn Fn()); 5] = [
            ("content", &|| fs::write(&file, "hellO").unwrap()),
            ("date", &|| set_modified(&file, SystemTime::UNIX_EPOCH)),
            ("flag", &|| {
                let mut p = fs::metadata(&file).unwrap().permissions();
                p.set_readonly(true);
                fs::set_permissions(&file, p).unwrap();
            }),
            ("extra", &|| fs::write(b.join("extra"), "").unwrap()),
            ("missing", &|| fs::remove_file(&file).unwrap()),
        ];
        for (what, change) in changes {
            change();
            assert!(compare_trees(&a, &b).is_err(), "{what}");
            clear_readonly(&b);
            fs::remove_dir_all(&b).unwrap();
            small(&b);
        }
    }

    #[test]
    fn the_sample_has_the_awkward_cases() {
        let dir = tempfile::tempdir().unwrap();
        sample_tree(dir.path());
        let paths: Vec<_> =
            walkdir::WalkDir::new(dir.path()).into_iter().map(|e| e.unwrap().into_path()).collect();
        assert!(paths.iter().any(|p| p.as_os_str().len() > 300));
        assert!(paths.iter().filter(|p| p.is_file()).count() > 500);
        assert!(dir.path().join("日本語/ünï.txt").is_file());
        clear_readonly(dir.path());
    }
}

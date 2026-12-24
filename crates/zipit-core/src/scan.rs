//! Finds what to pack, recognises file kinds by content, and picks the order.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::windows::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use walkdir::WalkDir;

use crate::safe_path::{NameSet, fold_case, link_stays_inside, safe_join};
use crate::{Error, Progress, Result, Skipped, go_on, winfs};

/// Files of one kind are packed together, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    Text,
    Executable,
    Other,
    /// Already compressed: pictures, music, video, archives.
    Packed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemKind {
    File { size: u64, kind: FileKind },
    Dir,
    Link { target: String, is_dir: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScanItem {
    pub source: PathBuf,
    /// The name in the archive: relative, with `/`.
    pub stored: String,
    pub kind: ItemKind,
    pub modified_ns: i64,
    pub readonly: bool,
    pub hidden: bool,
}

#[derive(Default)]
pub struct Scan {
    pub items: Vec<ScanItem>,
    pub skipped: Vec<Skipped>,
    /// Whether some of `skipped` could have been packed if Windows had let us read it.
    pub unreadable: bool,
    pub excluded: Vec<PathBuf>,
    pub total_bytes: u64,
}

/// Lists everything in `inputs`, except the files in `exclude`; those that were found go
/// into [`Scan::excluded`].
///
/// A single folder is stored without its own name, because extracting creates a folder
/// named after the archive. Several inputs each keep their name.
pub fn scan(inputs: &[PathBuf], exclude: &[PathBuf], progress: &dyn Progress) -> Result<Scan> {
    let mut scan = list(inputs, exclude, progress)?;
    scan.finish(progress)?;
    Ok(scan)
}

/// Lists each input with its name in a folder of an archive that is there already. Unlike
/// with [`scan`], a single folder keeps its name too.
///
/// `listed` was found before by [`list_into`], and gets the names it has there.
pub(crate) fn scan_into(
    inputs: &[(PathBuf, String)],
    listed: &[ScanItem],
    exclude: &[PathBuf],
    progress: &dyn Progress,
) -> Result<Scan> {
    let mut scan = list_into(inputs, exclude, progress)?;
    for item in listed {
        go_on(progress)?;
        // It may have changed since.
        let follow = !matches!(item.kind, ItemKind::Link { .. });
        match read_item(&item.source, item.stored.clone(), follow) {
            Ok(Ok(item)) => scan.items.push(item),
            Ok(Err(reason)) => scan.unreadable(&item.source, reason),
            Err(source) => return Err(Error::Io { path: item.source.clone(), source }),
        }
    }
    scan.finish(progress)?;
    scan.count_bytes();
    Ok(scan)
}

/// Like [`list`], but each input keeps its name and goes into a folder of an archive.
pub fn list_into(
    inputs: &[(PathBuf, String)],
    exclude: &[PathBuf],
    progress: &dyn Progress,
) -> Result<Scan> {
    let inputs: Vec<_> = inputs.iter().map(|(input, folder)| (&**input, Some(&**folder))).collect();
    list_all(&inputs, exclude, progress)
}

/// Like [`scan`], but without opening every file, which takes a virus scanner much longer.
/// The kinds are not known, and the order is the one on the disk.
pub fn list(inputs: &[PathBuf], exclude: &[PathBuf], progress: &dyn Progress) -> Result<Scan> {
    if inputs.is_empty() {
        return Err(Error::NothingToPack);
    }
    let single = inputs.len() == 1 && inputs.iter().all(|input| input.is_dir());
    let folder = if single { None } else { Some("") };
    let inputs: Vec<_> = inputs.iter().map(|input| (&**input, folder)).collect();
    list_all(&inputs, exclude, progress)
}

/// Each input goes into this folder of the archive. Without one, its content goes to the top.
fn list_all(
    inputs: &[(&Path, Option<&str>)],
    exclude: &[PathBuf],
    progress: &dyn Progress,
) -> Result<Scan> {
    let exclude: Vec<String> =
        exclude.iter().filter_map(|p| Some(fold_path(&real_path(p)?))).collect();
    let mut scan = Scan::default();
    let mut names = NameSet::new();
    for &(input, folder) in inputs {
        fs::metadata(input).map_err(|source| Error::Io { path: input.to_path_buf(), source })?;
        let prefix = if let Some(folder) = folder {
            let in_folder =
                |name| if folder.is_empty() { name } else { format!("{folder}/{name}") };
            match input_name(input).map(in_folder) {
                Some(name) if !names.contains(&name) => name,
                Some(_) => {
                    scan.skip(input, "another item already has this name");
                    continue;
                }
                None => {
                    scan.skip(input, "it has no name that can be stored");
                    continue;
                }
            }
        } else {
            String::new()
        };
        scan.walk(input, &prefix, &exclude, &mut names, progress)?;
    }
    scan.count_bytes();
    Ok(scan)
}

/// Recognises a file by its first bytes; 4 KB is enough.
pub fn detect(head: &[u8]) -> FileKind {
    const PACKED: [&[u8]; 21] = [
        b"\x89PNG",
        b"\xff\xd8\xff",
        b"GIF8",
        b"PK\x03\x04",
        b"PK\x05\x06",
        b"7z\xbc\xaf\x27\x1c",
        b"Rar!\x1a\x07",
        b"\x1f\x8b",
        b"BZh",
        b"\xfd7zXZ\0",
        b"\x28\xb5\x2f\xfd",
        b"\x04\x22\x4d\x18",
        b"MSCF",
        b"ZIPIT\x1a",
        b"OggS",
        b"fLaC",
        b"ID3",
        b"\xff\xfb",
        b"\xff\xf3",
        b"\xff\xf2",
        b"\x1a\x45\xdf\xa3",
    ];
    if PACKED.iter().any(|magic| head.starts_with(magic))
        || head.get(4..8) == Some(b"ftyp")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
    {
        return FileKind::Packed;
    }
    if head.starts_with(b"MZ") {
        return FileKind::Executable;
    }
    let is_utf8 = match std::str::from_utf8(head) {
        Ok(_) => true,
        // The sample may end in the middle of a letter.
        Err(e) => e.error_len().is_none(),
    };
    let has_binary = head.iter().any(|b| *b < b' ' && !b"\t\n\r\x0c\x1b".contains(b));
    if is_utf8 && !has_binary { FileKind::Text } else { FileKind::Other }
}

/// The path with links, short names and `..` resolved. The file itself need not exist.
fn real_path(path: &Path) -> Option<PathBuf> {
    let full = std::path::absolute(path).ok()?;
    Some(fs::canonicalize(full.parent()?).ok()?.join(full.file_name()?))
}

fn fold_path(path: &Path) -> String {
    fold_case(&path.to_string_lossy())
}

fn input_name(input: &Path) -> Option<String> {
    let full = std::path::absolute(input).ok()?;
    Some(full.file_name()?.to_str()?.to_owned())
}

impl Scan {
    fn count_bytes(&mut self) {
        let size = |item: &ScanItem| match item.kind {
            ItemKind::File { size, .. } => size,
            _ => 0,
        };
        self.total_bytes = self.items.iter().map(size).sum();
    }

    fn unreadable(&mut self, path: &Path, error: impl ToString) {
        self.unreadable = true;
        self.skip(path, &error.to_string());
    }

    fn skip(&mut self, path: &Path, reason: &str) {
        self.skipped.push(Skipped { path: path.to_path_buf(), reason: reason.to_owned() });
    }

    fn walk(
        &mut self,
        root: &Path,
        prefix: &str,
        exclude: &[String],
        names: &mut NameSet,
        progress: &dyn Progress,
    ) -> Result<()> {
        let real_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let mut walker = WalkDir::new(root).into_iter();
        while let Some(entry) = walker.next() {
            go_on(progress)?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    let path = e.path().unwrap_or(root).to_path_buf();
                    self.unreadable(&path, e);
                    continue;
                }
            };
            let relative = entry.path().strip_prefix(root).unwrap_or(Path::new(""));
            let Some(stored) = stored_name(prefix, relative) else {
                self.skip(entry.path(), "its name isn't valid Unicode");
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            };
            if stored.is_empty() {
                continue; // the single folder itself
            }
            // Joining nothing would add a backslash.
            let is_root = relative.as_os_str().is_empty();
            let real = if is_root { real_root.clone() } else { real_root.join(relative) };
            if exclude.contains(&fold_path(&real)) {
                self.excluded.push(entry.into_path());
                continue;
            }
            let problem = match safe_join(Path::new(""), &stored) {
                Err(reason) => Some(reason),
                Ok(_) if !names.insert(&stored) => Some("another item already has this name"),
                Ok(_) => None,
            };
            if let Some(reason) = problem {
                self.skip(entry.path(), reason);
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            match read_item(entry.path(), stored, entry.depth() == 0) {
                Ok(Ok(item)) => self.items.push(item),
                Ok(Err(reason)) => self.skip(entry.path(), reason),
                Err(e) => self.unreadable(entry.path(), e),
            }
        }
        Ok(())
    }

    /// Detects file kinds, then sorts: folders, similar files side by side, links.
    fn finish(&mut self, progress: &dyn Progress) -> Result<()> {
        self.items.par_iter_mut().try_for_each(|item| -> Result<()> {
            go_on(progress)?;
            if let ItemKind::File { kind, .. } = &mut item.kind {
                // A file that can't be read is reported later, when it is packed.
                *kind = read_head(&item.source).map_or(FileKind::Other, |head| detect(&head));
            }
            Ok(())
        })?;
        self.items.sort_by_cached_key(|item| {
            let (group, kind) = match item.kind {
                ItemKind::Dir => (0, None),
                ItemKind::File { kind, .. } => (1, Some(kind)),
                ItemKind::Link { .. } => (2, None),
            };
            let extension = match kind {
                Some(_) => Path::new(&item.stored).extension().map(|e| e.to_ascii_lowercase()),
                None => None,
            };
            (group, kind, extension, item.stored.clone())
        });
        Ok(())
    }
}

fn stored_name(prefix: &str, relative: &Path) -> Option<String> {
    let mut name = prefix.to_owned();
    for part in relative {
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part.to_str()?);
    }
    Some(name)
}

/// The item, or why it can't be packed even though it can be read. An input that is itself
/// a link is packed as what it points to.
fn read_item(
    source: &Path,
    stored: String,
    is_input: bool,
) -> io::Result<std::result::Result<ScanItem, &'static str>> {
    let meta = if is_input { fs::metadata(source)? } else { fs::symlink_metadata(source)? };
    let kind = if meta.is_symlink() {
        let target = fs::read_link(source)?;
        let Some(target) = target.to_str().map(|target| target.replace('\\', "/")) else {
            return Ok(Err("the link's target isn't valid Unicode"));
        };
        if !link_stays_inside(&stored, &target) {
            return Ok(Err("link points outside the folder"));
        }
        ItemKind::Link { target, is_dir: meta.file_type().is_symlink_dir() }
    } else if meta.is_dir() {
        ItemKind::Dir
    } else {
        ItemKind::File { size: meta.len(), kind: FileKind::Other }
    };
    let flags = meta.file_attributes();
    Ok(Ok(ScanItem {
        source: source.to_path_buf(),
        stored,
        kind,
        modified_ns: modified_ns(&meta),
        readonly: flags & winfs::READONLY != 0,
        hidden: flags & winfs::HIDDEN != 0,
    }))
}

/// Nanoseconds since 1970. Dates outside 1677 to 2262 don't fit and become 1970.
fn modified_ns(meta: &Metadata) -> i64 {
    let Ok(date) = meta.modified() else { return 0 };
    match date.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(0),
        Err(before) => i64::try_from(before.duration().as_nanos()).map_or(0, |ns| -ns),
    }
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(4096);
    File::open(path)?.take(4096).read_to_end(&mut head)?;
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::CancelAt;
    use std::fs;
    use std::os::windows::ffi::OsStringExt;

    fn names(scan: &Scan) -> Vec<&str> {
        scan.items.iter().map(|i| i.stored.as_str()).collect()
    }

    #[test]
    fn kinds_come_from_contents() {
        let packed: [&[u8]; 14] = [
            b"\x89PNG\r\n\x1a\n",
            b"\xff\xd8\xff\xe0",
            b"GIF89a",
            b"RIFF\x10\0\0\0WEBPVP8 ",
            b"PK\x03\x04",
            b"7z\xbc\xaf\x27\x1c",
            b"Rar!\x1a\x07",
            b"\x1f\x8b\x08",
            b"\xfd7zXZ\0",
            b"\x28\xb5\x2f\xfd",
            b"OggS",
            b"fLaC",
            b"ID3\x04",
            b"\0\0\0\x20ftypisom",
        ];
        for head in packed {
            assert_eq!(detect(head), FileKind::Packed, "{head:?}");
        }
        assert_eq!(detect(b"MZ\x90\0\x03\0\0\0"), FileKind::Executable);
        assert_eq!(detect("hello, ünï\r\n".as_bytes()), FileKind::Text);
        assert_eq!(detect(b"RIFF\x10\0\0\0WAVEfmt "), FileKind::Other);
        assert_eq!(detect(&[0, 1, 2, 255]), FileKind::Other);
        assert_eq!(detect(b""), FileKind::Text);
    }

    #[test]
    fn text_cut_in_the_middle_of_a_letter_is_still_text() {
        let head = "ü".repeat(3000).into_bytes();
        assert_eq!(detect(&head[..4095]), FileKind::Text);
    }

    #[test]
    fn one_folder_is_stored_without_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("MyGame/data")).unwrap();
        fs::write(dir.path().join("MyGame/readme.txt"), "hi").unwrap();
        let scan = scan(&[dir.path().join("MyGame")], &[], &()).unwrap();
        assert_eq!(names(&scan), ["data", "readme.txt"]);
        assert_eq!(scan.total_bytes, 2);
    }

    #[test]
    fn several_inputs_keep_their_names() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("A")).unwrap();
        fs::write(dir.path().join("A/x"), "1").unwrap();
        fs::write(dir.path().join("b.txt"), "2").unwrap();
        let scan = scan(&[dir.path().join("A"), dir.path().join("b.txt")], &[], &()).unwrap();
        assert_eq!(names(&scan), ["A", "A/x", "b.txt"]);
    }

    #[test]
    fn two_inputs_with_the_same_name_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["1", "2"] {
            fs::create_dir(dir.path().join(d)).unwrap();
            fs::write(dir.path().join(d).join("same.txt"), d).unwrap();
        }
        let inputs = [dir.path().join("1/same.txt"), dir.path().join("2/same.txt")];
        let scan = scan(&inputs, &[], &()).unwrap();
        assert_eq!(names(&scan), ["same.txt"]);
        assert_eq!(scan.skipped.len(), 1);
        assert_eq!(scan.skipped[0].path, inputs[1]);
    }

    #[test]
    fn similar_files_sit_together() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [
            ("a.png", &b"\x89PNG\r\n\x1a\n"[..]),
            ("b.exe", b"MZ\x90\0\x03\0"),
            ("c.txt", b"text"),
            ("d.dat", &[0, 1, 2, 255]),
            ("e.ini", b"text"),
            ("f.txt", b"text"),
        ] {
            fs::write(dir.path().join(name), data).unwrap();
        }
        let scan = scan(&[dir.path().to_path_buf()], &[], &()).unwrap();
        assert_eq!(names(&scan), ["e.ini", "c.txt", "f.txt", "b.exe", "d.dat", "a.png"]);
    }

    #[test]
    fn listing_does_not_look_into_the_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let listed = list(&[dir.path().to_path_buf()], &[], &()).unwrap();
        assert_eq!(listed.total_bytes, 8);
        assert_eq!(listed.items[0].kind, ItemKind::File { size: 8, kind: FileKind::Other });
    }

    #[test]
    fn excluded_files_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("keep"), "1").unwrap();
        fs::write(dir.path().join("Öut.zipit"), "2").unwrap();
        let scan = scan(&[dir.path().to_path_buf()], &[dir.path().join("öut.zipit")], &()).unwrap();
        assert_eq!(names(&scan), ["keep"]);
        assert!(scan.skipped.is_empty());
    }

    #[test]
    fn links_leading_outside_are_reported_and_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("root"), dir.path().join("outside"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        zipit_testkit::junction(&root.join("jump"), &outside);
        let scan = scan(std::slice::from_ref(&root), &[], &()).unwrap();
        assert_eq!(names(&scan), [""; 0]);
        assert_eq!(scan.skipped.len(), 1);
        assert_eq!(scan.skipped[0].path, root.join("jump"));
        assert_eq!(scan.skipped[0].reason, "link points outside the folder");
    }

    #[test]
    fn names_that_are_not_valid_unicode_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join(std::ffi::OsString::from_wide(&[0x61, 0xD800]));
        fs::write(&odd, "x").unwrap();
        let scan = scan(&[dir.path().to_path_buf()], &[], &()).unwrap();
        assert!(scan.items.is_empty());
        assert_eq!(scan.skipped[0].path, odd);
    }

    #[test]
    fn looking_for_files_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..100 {
            fs::write(dir.path().join(i.to_string()), "x").unwrap();
        }
        // While listing the files, and while reading their first bytes.
        for call in [20, 150] {
            let result = scan(&[dir.path().to_path_buf()], &[], &CancelAt::call(call));
            assert!(matches!(result, Err(crate::Error::Cancelled)), "call {call}");
        }
    }

    #[test]
    fn missing_input_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        match scan(std::slice::from_ref(&missing), &[], &()) {
            Err(crate::Error::Io { path, .. }) => assert_eq!(path, missing),
            other => panic!("{:?}", other.map(|s| s.items.len())),
        }
    }
}

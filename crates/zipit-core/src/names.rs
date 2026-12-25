//! The names zipit suggests for new archives and folders.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::format::{Entry, EntryKind};
use crate::safe_path::fold_case;

/// The endings of archives zipit opens. Many other files, such as documents, are archives
/// inside too, but nobody thinks of them that way.
const ENDINGS: [&str; 36] = [
    "zipit", "zip", "zipx", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz",
    "zst", "tzst", "cbz", "cbr", "cb7", "lz4", "br", "lz", "tlz", "z", "taz", "iso", "cab", "wim",
    "swm", "esd", "lzma", "cpio", "deb", "rpm", "lzh", "lha", "arj",
];

/// Whether a file with this name should be an archive.
pub fn has_archive_name(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let Some((before, ending)) = name.rsplit_once('.') else { return false };
    let number = ending.strip_prefix('r').unwrap_or(ending);
    let is_number = |len| number.len() >= len && number.bytes().all(|b| b.is_ascii_digit());
    match number.len() == ending.len() {
        // `a.7z.001`
        true if is_number(3) => has_archive_name(Path::new(before)),
        // `a.r00` belongs to `a.rar`.
        false if is_number(2) => true,
        _ => ENDINGS.contains(&ending),
    }
}

/// Whether everything is in one folder with the name of `dest`, so that `MyGame.zip` would
/// become `MyGame\MyGame`. `dest` is a folder just for this archive.
pub fn has_double_folder(entries: &[Entry], dest: &Path) -> bool {
    let name = fold_case(&dest.file_name().unwrap_or_default().to_string_lossy());
    let is_inside = |entry: &Entry| match entry.path.split_once('/') {
        Some((top, _)) => fold_case(top) == name,
        None => fold_case(&entry.path) == name && matches!(entry.kind, EntryKind::Dir),
    };
    !name.is_empty() && !entries.is_empty() && entries.iter().all(is_inside)
}

/// Beside the first item and named after it. A drive has no obvious name, and an archive
/// can't be packed into itself.
pub fn default_archive(paths: &[PathBuf]) -> Option<PathBuf> {
    let path = std::path::absolute(paths.first()?).ok()?;
    let mut name = if path.is_file() { path.file_stem() } else { path.file_name() }?.to_owned();
    name.push(".zipit");
    let archive = path.with_file_name(name);
    let is_archive = |path: &PathBuf| {
        std::path::absolute(path)
            .is_ok_and(|path| path.as_os_str().eq_ignore_ascii_case(archive.as_os_str()))
    };
    (!paths.iter().any(is_archive)).then_some(archive)
}

/// Beside the archive and named after it. If that would be the name of the archive itself
/// or of another file, " (extracted)" is added.
pub fn default_folder(archive: &Path) -> PathBuf {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    // `a.7z.001` is a part of `a.7z`.
    let whole = match name.rsplit_once('.') {
        Some((whole, part)) if part.len() >= 3 && digits(part) && whole.contains('.') => whole,
        _ => &*name,
    };
    let stem = Path::new(whole).file_stem().unwrap_or_default().to_string_lossy();
    let is_rar = whole.to_lowercase().ends_with(".rar");
    let stem = match stem.rsplit_once('.') {
        Some((before, end)) => match &*end.to_lowercase() {
            "tar" => before,
            end if is_rar
                && end.strip_prefix("part").is_some_and(|n| !n.is_empty() && digits(n)) =>
            {
                before
            }
            _ => &*stem,
        },
        None => &*stem,
    };
    // Windows drops spaces and dots at the end of names.
    let stem = stem.trim_end_matches([' ', '.']);
    let folder = archive.with_file_name(stem);
    if stem.is_empty() || stem == name || folder.is_file() {
        return archive
            .with_file_name(format!("{} (extracted)", if stem.is_empty() { &name } else { stem }));
    }
    folder
}

/// `name (2).zipit`, or the next number that is free.
pub fn another_name(path: &Path) -> PathBuf {
    another_name_if(path, is_free)
}

/// `name (2)`, or the next number that is free. Folders have no extension, whatever dots there
/// are in the name.
pub fn another_folder(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default();
    let is_free = |path: &Path| path.symlink_metadata().is_err();
    first_free(path, is_free, |n| [name, OsStr::new(&format!(" ({n})"))].into_iter().collect())
}

/// Like `another_name`, but `is_free` decides which one is.
pub fn another_name_if(path: &Path, is_free: impl Fn(&Path) -> bool) -> PathBuf {
    let mut ending = OsString::new();
    let mut stem = Path::new(path.file_name().unwrap_or_default());
    // `a.tar.gz` has two.
    for only_tar in [false, true] {
        let Some(extension) = stem.extension() else { break };
        if !only_tar || extension.eq_ignore_ascii_case("tar") {
            ending = [OsStr::new("."), extension, &ending].into_iter().collect();
            stem = Path::new(stem.file_stem().unwrap_or_default());
        }
    }
    first_free(path, is_free, |n| {
        let mut name = stem.as_os_str().to_owned();
        name.push(format!(" ({n})"));
        name.push(&ending);
        name
    })
}

/// This name, or one with a number at its end if it is taken.
pub(crate) fn free_name(path: &Path) -> PathBuf {
    if path.symlink_metadata().is_err() {
        return path.to_path_buf();
    }
    let name = path.file_name().unwrap_or_default();
    first_free(path, is_free, |n| [name, OsStr::new(&format!("-{n}"))].into_iter().collect())
}

/// Nor may there be parts with that name.
fn is_free(path: &Path) -> bool {
    let mut part = path.as_os_str().to_owned();
    part.push(".001");
    [path, Path::new(&part)].iter().all(|path| path.symlink_metadata().is_err())
}

fn first_free(
    path: &Path,
    is_free: impl Fn(&Path) -> bool,
    name: impl Fn(u32) -> OsString,
) -> PathBuf {
    let mut n = 2;
    loop {
        let free = path.with_file_name(name(n));
        if is_free(&free) {
            return free;
        }
        n += 1;
    }
}

/// Windows reads the last two characters of `"D:\\"` as a quote that belongs to the name.
pub fn from_shell(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_suffix('"')) {
        Some(text) => format!("{text}\\").into(),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn archive(paths: &[&Path]) -> Option<PathBuf> {
        default_archive(&paths.iter().map(|path| path.to_path_buf()).collect::<Vec<_>>())
    }

    #[test]
    fn archives_are_named_after_the_first_item() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        fs::create_dir(dir.join("My Game v1.2")).unwrap();
        fs::write(dir.join("notes.txt"), "").unwrap();
        let (folder, file) = (dir.join("My Game v1.2"), dir.join("notes.txt"));
        assert_eq!(archive(&[&folder, &file]), Some(dir.join("My Game v1.2.zipit")));
        assert_eq!(archive(&[&file, &folder]), Some(dir.join("notes.zipit")));
        assert_eq!(archive(&[&folder.join(".")]), Some(dir.join("My Game v1.2.zipit")));
    }

    #[test]
    fn some_things_have_no_obvious_name() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.zipit", "b.txt", "B.ZIPIT"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(archive(&[]), None);
        assert_eq!(archive(&[Path::new(r"C:\")]), None);
        assert_eq!(archive(&[&dir.path().join("a.zipit")]), None);
        assert_eq!(archive(&[&dir.path().join("b.txt"), &dir.path().join("B.ZIPIT")]), None);
    }

    #[test]
    fn a_quote_at_the_end_was_a_backslash() {
        for (given, meant) in
            [("D:\"", r"D:\"), ("C:\\My Games\"", r"C:\My Games\"), ("a b", "a b")]
        {
            assert_eq!(from_shell(given.into()).as_os_str(), meant);
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let (v1, v1_2) = (dir.path().join("My v1.2.zipit"), dir.path().join("My v1.2 (2).zipit"));
        assert_eq!(another_name(&v1), v1_2);
        fs::create_dir(&v1_2).unwrap();
        assert_eq!(another_name(&v1), dir.path().join("My v1.2 (3).zipit"));
        assert_eq!(another_name(&dir.path().join("plain")), dir.path().join("plain (2)"));
        for (name, other) in [("v1.2.tar.gz", "v1.2 (2).tar.gz"), ("a.txt.gz", "a.txt (2).gz")] {
            assert_eq!(another_name(&dir.path().join(name)), dir.path().join(other));
        }
    }

    #[test]
    fn names_of_archives() {
        for name in [
            "a.zipit",
            "a.ZIP",
            "a.zipx",
            "a.7z",
            "a.rar",
            "a.tar",
            "a.tar.gz",
            "a.tgz",
            "a.gz",
            "a.bz2",
            "a.tbz",
            "a.tbz2",
            "a.xz",
            "a.txz",
            "a.zst",
            "a.tzst",
            "a.cbz",
            "a.cbr",
            "a.cb7",
            "a.lz4",
            "a.br",
            "a.lz",
            "a.tlz",
            "a.Z",
            "a.taz",
            "a.iso",
            "a.cab",
            "a.wim",
            "a.lzma",
            "a.cpio",
            "a.deb",
            "a.rpm",
            "a.lzh",
            "a.lha",
            "a.arj",
            "a.part2.rar",
            "a.r00",
            "a.R15",
            "a.7z.001",
            "a.zip.012",
            "1.2.7z.0001",
        ] {
            assert!(has_archive_name(&Path::new(r"D:\x.y").join(name)), "{name}");
        }
        for name in [
            "zip",
            "a",
            "report.docx",
            "game.jar",
            "photo.jpg",
            "a.zip.bak",
            "a.txt.001",
            "a.001",
            "a.12",
            "a.r1",
            "a.r",
            "a.",
            "a.img",
        ] {
            assert!(!has_archive_name(&Path::new(r"D:\x.zip").join(name)), "{name}");
        }
    }

    #[test]
    fn a_folder_is_not_doubled() {
        let entry = |path: &str| Entry {
            path: path.trim_end_matches('/').into(),
            kind: match path.ends_with('/') {
                true => EntryKind::Dir,
                false => EntryKind::File { size: 0, runs: vec![] },
            },
            modified_ns: 0,
            readonly: false,
            hidden: false,
        };
        for (paths, is_double) in [
            (&["MyGame/", "MyGame/data/a", "MyGame/b"][..], true),
            (&["MyGame/data/a"], true),
            (&["mygame/data/a", "MYGAME/b"], true),
            (&["MyGame/data/a", "readme.txt"], false),
            (&["MyGame 2/data/a"], false),
            // This one is a file.
            (&["MyGame"], false),
            (&[], false),
        ] {
            let entries: Vec<_> = paths.iter().map(|path| entry(path)).collect();
            let found = has_double_folder(&entries, Path::new(r"D:\MyGame"));
            assert_eq!(found, is_double, "{paths:?}");
        }
        assert!(!has_double_folder(&[entry("a/b")], Path::new(r"D:\")));
    }

    #[test]
    fn folders_are_named_after_the_archive() {
        for (archive, folder) in [
            (r"D:\MyGame.zipit", r"D:\MyGame"),
            (r"D:\My Game v1.2.zipit", r"D:\My Game v1.2"),
            (r"D:\a.tar.gz", r"D:\a"),
            (r"D:\a.TAR.zst", r"D:\a"),
            (r"D:\a.tgz", r"D:\a"),
            (r"D:\a.part1.rar", r"D:\a"),
            (r"D:\a.PART01.rar", r"D:\a"),
            (r"D:\a.r00", r"D:\a"),
            (r"D:\a.7z.001", r"D:\a"),
            (r"D:\a.tar.gz.002", r"D:\a"),
            (r"D:\a.001", r"D:\a"),
            (r"D:\a.part1.zip", r"D:\a.part1"),
            (r"D:\a.part.rar", r"D:\a.part"),
            (r"D:\1.2.001.rar", r"D:\1.2.001"),
            (r"D:\notes.txt.gz", r"D:\notes.txt"),
            (r"D:\noext", r"D:\noext (extracted)"),
            (r"D:\.zipit", r"D:\.zipit (extracted)"),
            // Windows would drop the space and the dots.
            (r"D:\end .zipit", r"D:\end"),
            (r"D:\....zipit", r"D:\....zipit (extracted)"),
        ] {
            assert_eq!(default_folder(Path::new(archive)), Path::new(folder), "{archive}");
        }
    }

    #[test]
    fn a_file_with_the_folders_name_is_not_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes"), "").unwrap();
        let folder = default_folder(&dir.path().join("notes.zipit"));
        assert_eq!(folder, dir.path().join("notes (extracted)"));
    }
}

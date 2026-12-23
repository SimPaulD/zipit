//! The names zipit suggests for new archives and folders.

use std::path::{Path, PathBuf};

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
    let stem = path.file_stem().unwrap_or_default();
    let numbered = |n: u32| {
        let mut name = stem.to_owned();
        name.push(format!(" ({n})"));
        if let Some(extension) = path.extension() {
            name.push(".");
            name.push(extension);
        }
        path.with_file_name(name)
    };
    let mut n = 2;
    while numbered(n).symlink_metadata().is_ok() {
        n += 1;
    }
    numbered(n)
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

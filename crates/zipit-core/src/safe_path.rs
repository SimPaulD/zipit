//! Turns names stored in an archive into destination paths that can't escape.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::winfs;

/// Windows' own limits, in units of UTF-16.
const LONGEST_PART: usize = 255;
const LONGEST_PATH: usize = 32_767;
/// Nobody nests folders this deep on purpose, and Windows takes minutes to make more.
const MOST_LEVELS: usize = 1000;

/// The destination for a stored name, or the reason it is refused.
pub fn safe_join(dest: &Path, stored: &str) -> Result<PathBuf, &'static str> {
    if is_longer(stored, LONGEST_PATH) {
        return Err("the name with its folders is too long for Windows");
    }
    if stored.split('/').nth(MOST_LEVELS).is_some() {
        return Err("it is inside too many folders");
    }
    let mut path = dest.to_path_buf();
    for part in stored.split('/') {
        check_part(part)?;
        path.push(part);
    }
    Ok(path)
}

fn check_part(part: &str) -> Result<(), &'static str> {
    if matches!(part, "" | "." | "..") {
        return Err("the name leads outside the folder");
    }
    if is_longer(part, LONGEST_PART) {
        return Err("the name is too long for Windows");
    }
    if part.chars().any(|c| c < ' ' || r#"<>:"|?*\"#.contains(c)) {
        return Err("the name has characters Windows doesn't allow");
    }
    if part.ends_with(['.', ' ']) {
        return Err("the name ends with a dot or space, which Windows doesn't allow");
    }
    if is_device(part) {
        return Err("the name is reserved by Windows");
    }
    Ok(())
}

fn is_longer(name: &str, limit: usize) -> bool {
    // UTF-16 never needs more units than UTF-8 needs bytes.
    name.len() > limit && name.encode_utf16().count() > limit
}

/// `CON`, `nul.txt` and the like open a device instead of a file.
fn is_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end().to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let number = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    number.is_some_and(|n| {
        let mut chars = n.chars();
        matches!((chars.next(), chars.next()), (Some('1'..='9' | '¹' | '²' | '³'), None))
    })
}

/// Whether a link stored at `link_path` can only lead to somewhere in the same folder tree.
///
/// `..` is accepted only at the start, because after another name it could pass
/// through a second link and end up somewhere else.
pub fn link_stays_inside(link_path: &str, target: &str) -> bool {
    if target.is_empty() || target.contains(':') || target.starts_with(['/', '\\']) {
        return false;
    }
    let mut depth = link_path.split('/').count() - 1;
    let mut went_down = false;
    for part in target.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." if went_down || depth == 0 => return false,
            ".." => depth -= 1,
            _ => went_down = true,
        }
    }
    true
}

/// Remembers names the way Windows compares them: without regard to case.
#[derive(Default)]
pub struct NameSet(HashSet<String>);

impl NameSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// False if Windows would treat `stored` as a name that is already in the set.
    pub fn insert(&mut self, stored: &str) -> bool {
        self.0.insert(fold_case(stored))
    }

    pub fn contains(&self, stored: &str) -> bool {
        self.0.contains(&fold_case(stored))
    }
}

/// Two names are the same to Windows if this is equal for both.
pub(crate) fn fold_case(name: &str) -> String {
    name.chars()
        .map(|c| match u16::try_from(c) {
            _ if c.is_ascii() => c.to_ascii_uppercase(),
            Ok(letter) => char::from_u32(winfs::upcase(letter).into()).unwrap_or(c),
            // Windows knows no capitals beyond the first 65,536 characters.
            Err(_) => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn ordinary_names_are_fine() {
        for (stored, want) in [
            ("a.txt", r"D:\out\a.txt"),
            ("dir/sub/b.bin", r"D:\out\dir\sub\b.bin"),
            ("日本語/ünï.txt", r"D:\out\日本語\ünï.txt"),
            (".gitignore", r"D:\out\.gitignore"),
            ("console.log", r"D:\out\console.log"),
            ("a..b", r"D:\out\a..b"),
            ("COM10", r"D:\out\COM10"),
        ] {
            assert_eq!(safe_join(Path::new(r"D:\out"), stored).unwrap(), Path::new(want));
        }
    }

    #[test]
    fn dangerous_names_are_refused() {
        for bad in [
            "",
            "..",
            ".",
            "../x",
            "a/../../x",
            "/x",
            "//srv/x",
            r"a\b",
            r"C:\x",
            "C:x",
            "a//b",
            "a/",
            "./a",
            "file.txt:hidden",
            "a\0b",
            "a\nb",
            "a?b",
            "a*b",
            "a<b",
            "a>b",
            "a|b",
            "a\"b",
            "end.",
            "end ",
            "dir./x",
            "CON",
            "con.txt",
            "a/NUL",
            "com1.log",
            "LPT9",
            "COM¹",
            "CONIN$",
            "aux .txt",
        ] {
            assert!(safe_join(Path::new(r"D:\out"), bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_longer_than_windows_allows_are_refused() {
        // Windows counts in units of UTF-16, where 😀 takes two.
        for (part, fits) in [
            ("a".repeat(255), true),
            ("a".repeat(256), false),
            ("日".repeat(255), true),
            ("😀".repeat(127), true),
            ("😀".repeat(128), false),
        ] {
            assert_eq!(safe_join(Path::new("out"), &part).is_ok(), fits, "{part}");
        }
        assert!(safe_join(Path::new("out"), &vec!["a"; 1000].join("/")).is_ok());
        assert!(safe_join(Path::new("out"), &vec!["a"; 1001].join("/")).is_err());
        assert!(safe_join(Path::new("out"), &vec!["a".repeat(250); 130].join("/")).is_ok());
        assert!(safe_join(Path::new("out"), &vec!["a".repeat(250); 131].join("/")).is_err());
    }

    #[test]
    fn links_must_stay_inside() {
        assert!(link_stays_inside("a/link", "../b.txt"));
        assert!(link_stays_inside("a/link", "b.txt"));
        assert!(link_stays_inside("a/link", r"..\c\b.txt"));
        assert!(!link_stays_inside("a/link", "../../b.txt"));
        assert!(!link_stays_inside("a/link", "x/../../../b.txt"));
        assert!(!link_stays_inside("link", r"C:\Windows"));
        assert!(!link_stays_inside("link", "C:x"));
        assert!(!link_stays_inside("link", "/x"));
        assert!(!link_stays_inside("link", r"\\srv\share"));
        assert!(!link_stays_inside("link", ""));
    }

    /// Asks the drive itself about every letter that has another case.
    #[test]
    fn names_collide_exactly_when_windows_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let mut wrong = Vec::new();
        let mut same = 0;
        for c in (0x80..=0xFFFF).filter_map(char::from_u32) {
            for other in [c.to_uppercase().next(), c.to_lowercase().next()] {
                let Some(other) = other.filter(|&other| other != c) else { continue };
                let path = dir.path().join(c.to_string());
                std::fs::write(&path, "").unwrap();
                let windows = dir.path().join(other.to_string()).exists();
                std::fs::remove_file(&path).unwrap();
                same += u32::from(windows);
                if (fold_case(&c.to_string()) == fold_case(&other.to_string())) != windows {
                    wrong.push((c, other, windows));
                }
            }
        }
        assert!(same > 1000, "{same}");
        assert!(wrong.is_empty(), "{} wrong, like {:?}", wrong.len(), &wrong[..wrong.len().min(5)]);
    }

    #[test]
    fn names_differing_only_by_case_collide() {
        let mut names = NameSet::new();
        assert!(names.insert("Dir/A.txt"));
        assert!(!names.insert("dir/a.TXT"));
        assert!(names.insert("Dir/b.txt"));
        assert!(names.insert("Ünï"));
        assert!(!names.insert("üNÏ"));
    }
}

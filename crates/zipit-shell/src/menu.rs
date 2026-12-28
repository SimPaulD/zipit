//! Which entries the right-click menu has for the selected files.

use std::path::{Path, PathBuf};

pub struct Item {
    pub path: PathBuf,
    pub is_folder: bool,
}

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub label: &'static str,
    /// What the app is started with.
    pub option: &'static str,
}

/// Every entry there is, in the order of the menu.
pub const ENTRIES: [Entry; 6] = [
    Entry { label: "Extract here", option: "--extract-here" },
    Entry { label: "Extract to folder", option: "--extract-to-folder" },
    Entry { label: "Test", option: "--test" },
    Entry { label: "Pack with zipit", option: "--pack" },
    Entry { label: "Pack as .zip", option: "--pack-zip" },
    Entry { label: "Checksum", option: "--checksum" },
];

/// What zipit opens. The installer and the package have the same list.
pub const TYPES: [&str; 24] = [
    "zipit", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "lz4", "br", "lz", "lzma",
    "z", "iso", "cab", "wim", "cpio", "deb", "rpm", "lzh", "lha", "arj",
];

fn is_archive(path: &Path) -> bool {
    path.extension().is_some_and(|ext| TYPES.iter().any(|known| ext.eq_ignore_ascii_case(known)))
}

/// Looks only at the names, because Explorer waits for the answer.
pub fn entries(selection: &[Item]) -> Vec<&'static Entry> {
    if selection.is_empty() {
        return Vec::new();
    }
    let files = selection.iter().all(|item| !item.is_folder);
    let archives = files && selection.iter().all(|item| is_archive(&item.path));
    let fits = |entry: &&Entry| match entry.option {
        "--pack" | "--pack-zip" => true,
        "--checksum" => files,
        _ => archives,
    };
    ENTRIES.iter().filter(fits).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(names: &[&str]) -> Vec<&'static str> {
        let item = |name: &&str| Item {
            path: Path::new(r"C:\").join(name.trim_end_matches('\\')),
            is_folder: name.ends_with('\\'),
        };
        let selection: Vec<_> = names.iter().map(item).collect();
        entries(&selection).iter().map(|entry| entry.label).collect()
    }

    #[test]
    fn the_entries_fit_what_is_selected() {
        let pack = ["Pack with zipit", "Pack as .zip"];
        let file = ["Pack with zipit", "Pack as .zip", "Checksum"];
        let archive = ["Extract here", "Extract to folder", "Test", file[0], file[1], file[2]];
        assert_eq!(labels(&["a.zip"]), archive);
        assert_eq!(labels(&["a.ZIP", "b.tar.gz", "c.Zipit"]), archive);
        assert_eq!(labels(&["a.txt"]), file);
        assert_eq!(labels(&["zip"]), file);
        assert_eq!(labels(&["a.zip", "a.txt"]), file);
        assert_eq!(labels(&["folder.zip\\"]), pack);
        assert_eq!(labels(&["a.zip", "folder\\"]), pack);
        assert!(labels(&[]).is_empty());
    }

    #[test]
    fn the_installer_knows_the_same_types_and_entries() {
        let hooks = include_str!("../../zipit-app/installer/hooks.nsh");
        let mut types = vec!["zipit"];
        types.extend(hooks.lines().filter_map(|line| {
            line.trim().strip_prefix("!insertmacro ${DO} \"")?.split('"').next()
        }));
        assert_eq!(types, TYPES);
        for entry in &ENTRIES {
            let text = format!("\"{}\" \"{}\"", entry.label, entry.option);
            assert!(hooks.contains(&text), "{text}");
        }
    }
}

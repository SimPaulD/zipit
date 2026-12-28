//! What the app was started for: by double click, from the right-click menu or by itself.

use std::ffi::OsString;
use std::path::PathBuf;

use zipit_core::names::from_shell;
use zipit_shell::list;

#[derive(Clone, Debug, PartialEq)]
pub enum Start {
    Empty,
    /// Show these, like files dropped on the window.
    Open(Vec<PathBuf>),
    Pack(Vec<PathBuf>),
    /// As a .zip, for people without zipit.
    PackZip(Vec<PathBuf>),
    /// Extract each archive into the folder it is in.
    ExtractHere(Vec<PathBuf>),
    /// Extract each archive into a folder of its own beside it.
    ExtractToFolder(Vec<PathBuf>),
    /// Look for damage in each archive.
    Test(Vec<PathBuf>),
    Checksum(Vec<PathBuf>),
}

impl Start {
    /// The files that were selected for an entry of the right-click menu, of which every
    /// process gets only one, and a name for the entry.
    pub fn selected(&mut self) -> Option<(&'static str, &mut Vec<PathBuf>)> {
        match self {
            Start::Empty | Start::Open(_) => None,
            Start::Pack(paths) => Some(("pack", paths)),
            Start::PackZip(paths) => Some(("pack-zip", paths)),
            Start::ExtractHere(paths) => Some(("extract-here", paths)),
            Start::ExtractToFolder(paths) => Some(("extract-to-folder", paths)),
            Start::Test(paths) => Some(("test", paths)),
            Start::Checksum(paths) => Some(("checksum", paths)),
        }
    }
}

/// `args` are the arguments after the program's name. Only the first can be an option.
pub fn parse(args: impl Iterator<Item = OsString>) -> Start {
    let mut args = args.peekable();
    let is_option = |arg: &OsString| arg.as_encoded_bytes().starts_with(b"--");
    let option = args.next_if(is_option);
    // Another window may have to find these, so they can't depend on the current folder.
    let full = |path: OsString| {
        let path = from_shell(path.into());
        std::path::absolute(&path).unwrap_or(path)
    };
    // The menu of the version in the Store has them all in one file.
    let listed = option.is_some().then(|| args.next_if(|arg| arg == "--list")).flatten();
    let paths: Vec<_> = match listed {
        Some(_) => args.next().and_then(|file| list::take(file.as_ref()).ok()).unwrap_or_default(),
        None => args.map(PathBuf::from).collect(),
    };
    let paths = paths.into_iter().map(|path| full(path.into()));
    match option.as_ref().map(|option| option.to_str()) {
        None => some(paths.collect(), Start::Open),
        Some(Some("--pack")) => some(paths.collect(), Start::Pack),
        Some(Some("--pack-zip")) => some(paths.collect(), Start::PackZip),
        Some(Some("--extract-here")) => some(paths.collect(), Start::ExtractHere),
        Some(Some("--extract-to-folder")) => some(paths.collect(), Start::ExtractToFolder),
        Some(Some("--test")) => some(paths.collect(), Start::Test),
        Some(Some("--checksum")) => some(paths.collect(), Start::Checksum),
        Some(_) => Start::Empty,
    }
}

fn some(paths: Vec<PathBuf>, start: fn(Vec<PathBuf>) -> Start) -> Start {
    if paths.is_empty() { Start::Empty } else { start(paths) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    fn start(args: &[&str]) -> Start {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn options_choose_what_happens() {
        let (a, b) = (PathBuf::from(r"C:\a b\ü.zipit"), PathBuf::from(r"D:\-x"));
        assert_eq!(start(&[]), Start::Empty);
        assert_eq!(start(&[r"C:\a b\ü.zipit"]), Start::Open(vec![a.clone()]));
        assert_eq!(start(&[r"C:\a b\ü.zipit", r"D:\-x"]), Start::Open(vec![a.clone(), b.clone()]));
        assert_eq!(
            start(&["--pack", r"C:\a b\ü.zipit", r"D:\-x"]),
            Start::Pack(vec![a.clone(), b])
        );
        let all = vec![a.clone()];
        assert_eq!(start(&["--extract-here", r"C:\a b\ü.zipit"]), Start::ExtractHere(all.clone()));
        let to_folder = start(&["--extract-to-folder", r"C:\a b\ü.zipit"]);
        assert_eq!(to_folder, Start::ExtractToFolder(all.clone()));
        assert_eq!(start(&["--pack-zip", r"C:\a b\ü.zipit"]), Start::PackZip(all.clone()));
        assert_eq!(start(&["--test", r"C:\a b\ü.zipit"]), Start::Test(all.clone()));
        assert_eq!(start(&["--checksum", r"C:\a b\ü.zipit"]), Start::Checksum(all));
    }

    #[test]
    fn many_files_come_in_a_list() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [PathBuf::from(r"C:\a b\ü.zipit"), PathBuf::from(r"D:\-x")];
        for (option, expected) in [
            ("--pack", Start::Pack(paths.to_vec())),
            ("--extract-here", Start::ExtractHere(paths.to_vec())),
        ] {
            let file = list::write(dir.path(), &paths).unwrap();
            assert_eq!(start(&[option, "--list", file.to_str().unwrap()]), expected);
            assert!(!file.exists());
            // It is gone now.
            assert_eq!(start(&[option, "--list", file.to_str().unwrap()]), Start::Empty);
        }
        assert_eq!(start(&["--pack", "--list"]), Start::Empty);
        assert_eq!(start(&["--list", r"C:\a"]), Start::Empty);
    }

    #[test]
    fn incomplete_or_unknown_options_do_nothing() {
        for args in [&["--pack"][..], &["--extract-here"], &["--unknown", r"C:\a"], &["--"]] {
            assert_eq!(start(args), Start::Empty, "{args:?}");
        }
    }

    #[test]
    fn names_are_completed_with_the_current_folder() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(start(&["-odd name"]), Start::Open(vec![here.join("-odd name")]));
    }

    #[test]
    fn names_that_are_not_valid_unicode_arrive_unchanged() {
        let mut name: Vec<u16> = r"C:\".encode_utf16().collect();
        name.push(0xD800);
        let name = OsString::from_wide(&name);
        assert_eq!(parse([name.clone()].into_iter()), Start::Open(vec![name.into()]));
    }

    #[test]
    fn a_quote_left_by_explorer_is_removed() {
        // "%1" for a drive becomes "C:\", where \" stands for a quote.
        assert_eq!(start(&["--pack", "D:\""]), Start::Pack(vec![r"D:\".into()]));
    }
}

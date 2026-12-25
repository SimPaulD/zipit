//! What the window says about time and problems, without technical words.

use std::io::ErrorKind;
use std::path::Path;

use serde::Serialize;
use zipit_core::checksum::Match;
use zipit_core::safe_path::safe_join;
use zipit_core::words::{count, size};
use zipit_core::{CantChange, Error};

/// Something to tell the user.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Message {
    pub title: String,
    /// More about it, or nothing.
    pub detail: String,
}

/// How long it will still take.
pub fn left(seconds: u64) -> String {
    let minutes = (seconds + 30) / 60;
    if seconds < 60 {
        "Less than a minute left".to_owned()
    } else if minutes < 60 {
        format!("About {minutes} min left")
    } else {
        // More detail would only make it jump around.
        let tens = (minutes + 5) / 10;
        match (tens / 6, tens % 6) {
            (hours, 0) => format!("About {hours} h left"),
            (hours, tens) => format!("About {hours} h {tens}0 min left"),
        }
    }
}

/// A file from an archive that should be shown.
pub fn cant_be_opened(detail: String) -> Message {
    Message { title: "This file can't be opened".to_owned(), detail }
}

pub fn explain(error: &Error) -> Message {
    let at = |path: &Path| path.display().to_string();
    let (title, detail) = match error {
        Error::Io { path, source } => {
            let reason = plain(&source.to_string());
            let title = match source.kind() {
                ErrorKind::StorageFull => "There isn't enough space",
                ErrorKind::PermissionDenied => "Windows doesn't allow this",
                ErrorKind::NotFound => "Something wasn't found",
                _ => "Windows reported a problem",
            };
            (title, format!("{}\n{reason}", at(path)))
        }
        Error::Gone(path) => (
            "The drive or folder disappeared",
            format!(
                "{}\nThe work isn't complete. What ends in .zipit-part there can be deleted.",
                at(path)
            ),
        ),
        Error::NotAnArchive => {
            ("This isn't an archive zipit can open", "It may be damaged.".to_owned())
        }
        Error::PasswordNeeded => ("This archive needs a password", String::new()),
        Error::WrongPassword => ("That password is wrong", String::new()),
        Error::MissingPart(path) => ("A part of this archive is missing", at(path)),
        Error::NotSupported(_) => ("zipit can't open this kind yet", format!("{error}.")),
        Error::Damaged(what) => ("This archive is damaged", sentence(what)),
        Error::NewerVersion => {
            ("This archive needs a newer zipit", "It was made by a later version.".to_owned())
        }
        Error::OutputExists(path) => ("This name is already taken", at(path)),
        Error::NoPart(path) => (
            "Choose another name",
            format!("{}\nThis looks like a part of the new archive, but isn't.", at(path)),
        ),
        Error::OutputIsInput(path) => (
            "Choose another name",
            format!("{}\nThis is one of the files to pack, and would be replaced.", at(path)),
        ),
        Error::WouldOverwrite(files) => {
            let exist = if files.len() == 1 { "exists" } else { "exist" };
            let title = format!("{} already {exist}", count(files.len() as u64, "file"));
            let examples: Vec<_> = files.iter().take(5).map(|file| at(file)).collect();
            return Message { title, detail: examples.join("\n") };
        }
        Error::NotEnoughSpace { needed, free } => {
            ("There isn't enough space", format!("{} needed, {} free.", size(*needed), size(*free)))
        }
        Error::NotEnoughMemory => (
            "This archive is too large for this PC",
            "It needs more memory than this PC can spare.".to_owned(),
        ),
        Error::NoSuchEntry(name) => ("This isn't in the archive", name.clone()),
        Error::CantCreate(_) => ("Choose another type", format!("{error}.")),
        Error::NoPasswordPossible => {
            ("This type can't have a password", sentence(&error.to_string()))
        }
        Error::SingleFile(_) => ("Choose another type", sentence(&error.to_string())),
        Error::TooManyParts => ("The parts are too small", sentence(&error.to_string())),
        Error::BadName(name) => (
            "Choose another name",
            format!("{name:?} is taken or has something in it that Windows doesn't allow."),
        ),
        Error::CantChange(why) => ("This archive can't be changed", sentence(&why.to_string())),
        Error::CantDrain(why) => {
            ("This archive can't be deleted on the way", sentence(&why.to_string()))
        }
        Error::PartlyExtracted(part) => (
            "This archive is partly extracted",
            format!(
                "What is extracted already is in {}. Open the archive on its own to continue.",
                part.display()
            ),
        ),
        Error::RestChanged(path) => (
            "Files are missing or were changed",
            format!("{} isn't as zipit left it. The archive stays as it is.", path.display()),
        ),
        Error::ChangedMeanwhile(path) => (
            "Another program has changed this archive",
            format!("{}\nNothing was saved. Open it again to see what is in it now.", at(path)),
        ),
        Error::NothingToPack => ("There is nothing to pack", String::new()),
        Error::Compression(why) => ("This couldn't be packed", why.clone()),
        Error::Cancelled => ("Cancelled", String::new()),
    };
    Message { title: title.to_owned(), detail }
}

/// What went wrong while an archive was extracted and deleted. Its files are the only ones left.
pub fn while_draining(error: &Error) -> Message {
    let Message { title, detail } = explain(error);
    let detail = match error {
        Error::Gone(path) => format!(
            "{}\nIt holds what is extracted already. Once it is back, open the archive to continue.",
            path.display()
        ),
        _ => detail,
    };
    Message { title, detail }
}

/// Without the number that Rust adds.
pub fn plain(error: &str) -> String {
    error.split(" (os error").next().unwrap_or(error).to_owned()
}

/// Why an archive has to stay as it is.
pub fn cant_change(why: CantChange) -> String {
    sentence(&why.to_string())
}

/// Why a change isn't possible, in one line.
pub fn refused(error: &Error) -> String {
    match error {
        Error::BadName(name) if safe_join(Path::new(""), name).is_ok() => {
            let name = name.rsplit('/').next().unwrap_or(name);
            format!("There is something called {name} already.")
        }
        Error::BadName(_) => "Windows doesn't allow this name.".to_owned(),
        error => explain(error).title,
    }
}

/// What came of comparing a file with a checksum, or nothing if there is none.
pub fn compared(text: &str, found: Match) -> String {
    match found {
        _ if text.trim().is_empty() => String::new(),
        Match::Same(kind) if Match::is_safe(kind) => {
            "✓ The same. This is exactly the file it should be.".to_owned()
        }
        Match::Same(kind) => format!(
            "✓ The same {kind}. The file isn't damaged, but {kind} can't show if someone changed \
             it on purpose."
        ),
        Match::Different(kind) => {
            format!("✗ Different {kind}. The file is damaged, or it is another one.")
        }
        Match::NotAChecksum => "This isn't a complete checksum.".to_owned(),
    }
}

fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), letters.as_str()),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::path::PathBuf;

    #[test]
    fn times_are_rough() {
        for (seconds, want) in [
            (0, "Less than a minute left"),
            (40, "Less than a minute left"),
            (61, "About 1 min left"),
            (170, "About 3 min left"),
            (3500, "About 58 min left"),
            (3590, "About 1 h left"),
            (5400, "About 1 h 30 min left"),
            (7300, "About 2 h left"),
        ] {
            assert_eq!(left(seconds), want, "{seconds}");
        }
    }

    #[test]
    fn refused_changes_are_explained_in_one_line() {
        for (name, want) in [
            ("a/b.txt", "There is something called b.txt already."),
            ("a:b", "Windows doesn't allow this name."),
            ("", "Windows doesn't allow this name."),
        ] {
            assert_eq!(refused(&Error::BadName(name.into())), want);
        }
        assert_eq!(
            cant_change(CantChange::ReadOnlyType),
            "Zipit can open this type, but not change it."
        );
    }

    #[test]
    fn problems_are_explained_in_plain_words() {
        let path = || PathBuf::from(r"D:\MyGame.zipit");
        let io = |code| Error::Io { path: path(), source: io::Error::from_raw_os_error(code) };
        for (error, title, detail) in [
            (io(112), "There isn't enough space", r"D:\MyGame.zipit"),
            (io(5), "Windows doesn't allow this", r"D:\MyGame.zipit"),
            (io(3), "Something wasn't found", r"D:\MyGame.zipit"),
            (io(1117), "Windows reported a problem", r"D:\MyGame.zipit"),
            (Error::NotAnArchive, "This isn't an archive zipit can open", ""),
            (Error::PasswordNeeded, "This archive needs a password", ""),
            (Error::WrongPassword, "That password is wrong", ""),
            (
                Error::MissingPart(r"D:\a.7z.002".into()),
                "A part of this archive is missing",
                r"D:\a.7z.002",
            ),
            (
                Error::NotSupported("archives that are split this way".into()),
                "zipit can't open this kind yet",
                "zipit can't open archives that are split this way.",
            ),
            (
                Error::Damaged("the file is cut short".into()),
                "This archive is damaged",
                "The file is cut short.",
            ),
            (Error::NewerVersion, "This archive needs a newer zipit", ""),
            (Error::OutputExists(path()), "This name is already taken", r"D:\MyGame.zipit"),
            (Error::OutputIsInput(path()), "Choose another name", r"D:\MyGame.zipit"),
            (Error::NoPart(path()), "Choose another name", r"D:\MyGame.zipit"),
            (Error::WouldOverwrite(vec![path()]), "1 file already exists", r"D:\MyGame.zipit"),
            (
                Error::NotEnoughSpace { needed: 2048, free: 1024 },
                "There isn't enough space",
                "2.0 KB needed, 1.0 KB free.",
            ),
            (Error::NotEnoughMemory, "This archive is too large for this PC", ""),
            (Error::NoSuchEntry("a.txt".into()), "This isn't in the archive", "a.txt"),
            (
                Error::CantCreate("rar".into()),
                "Choose another type",
                "zipit can't create .rar files. Choose .zipit, .zip, .7z or .tar.",
            ),
            (
                Error::NoPasswordPossible,
                "This type can't have a password",
                "Only .zipit, .7z and .zip files can have a password.",
            ),
            (
                Error::SingleFile("gz"),
                "Choose another type",
                "A .gz file holds a single file. Choose .tar.gz.",
            ),
            (
                Error::TooManyParts,
                "The parts are too small",
                "That would be more than 9,999 parts. Choose larger ones.",
            ),
            (Error::NothingToPack, "There is nothing to pack", ""),
            (Error::Compression("zstd: 12".into()), "This couldn't be packed", "zstd: 12"),
            (Error::Cancelled, "Cancelled", ""),
        ] {
            let message = explain(&error);
            assert_eq!(message.title, title, "{error:?}");
            assert!(message.detail.contains(detail), "{error:?}: {}", message.detail);
            assert!(!message.detail.contains("os error"), "{}", message.detail);
        }
    }
}

#[cfg(test)]
mod terms {
    /// The words alone, so that line breaks don't matter.
    fn words(text: &str) -> Vec<&str> {
        text.split_whitespace().collect()
    }

    #[test]
    fn the_terms_are_the_approved_text_and_the_licence() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let read = |path: &str| std::fs::read_to_string(format!("{root}/{path}")).unwrap();
        let design = read("docs/superpowers/specs/2026-12-23-zipit-design.md");
        let approved: Vec<_> = design
            .lines()
            .skip_while(|line| !line.starts_with("**Terms.**"))
            .filter_map(|line| line.strip_prefix("> "))
            .take(4)
            .collect();
        assert_eq!(approved.len(), 4);
        let terms = read("crates/zipit-app/installer/terms.txt");
        // The installer reads other letters wrong without a mark at the start.
        assert!(terms.is_ascii());
        assert_eq!(words(&terms), words(&(approved.join("\n") + "\n" + &read("LICENSE"))));
    }
}

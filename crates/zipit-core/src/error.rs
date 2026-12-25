use std::io;
use std::path::{Path, PathBuf};

use crate::{CantChange, CantDrain};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The drive was unplugged, or someone deleted the folder.
    #[error("{} is no longer there", .0.display())]
    Gone(PathBuf),
    #[error("this is not an archive zipit can open")]
    NotAnArchive,
    /// Not even the names can be read without it.
    #[error("this archive needs a password")]
    PasswordNeeded,
    #[error("that password is wrong")]
    WrongPassword,
    #[error("{} is missing, which is a part of this archive", .0.display())]
    MissingPart(PathBuf),
    /// Names what is in the way, as in "archives that are split this way".
    #[error("zipit can't open {0}")]
    NotSupported(String),
    #[error("the archive is damaged: {0}")]
    Damaged(String),
    #[error("this archive was made by a newer version of zipit")]
    NewerVersion,
    #[error("{} already exists", .0.display())]
    OutputExists(PathBuf),
    /// It has a number like a part, but no first part before it.
    #[error("{} looks like a part of this archive, but isn't; choose another name", .0.display())]
    NoPart(PathBuf),
    #[error("{} is one of the files to pack; choose another name for the archive", .0.display())]
    OutputIsInput(PathBuf),
    #[error("{} existing files would be overwritten", .0.len())]
    WouldOverwrite(Vec<PathBuf>),
    #[error("not enough free space: {needed} bytes needed, {free} available")]
    NotEnoughSpace { needed: u64, free: u64 },
    #[error("this archive needs more memory than this PC can spare")]
    NotEnoughMemory,
    #[error("the archive has no file or folder named {0}")]
    NoSuchEntry(String),
    /// The ending of its name.
    #[error("zipit can't create .{0} files. Choose .zipit, .zip, .7z or .tar")]
    CantCreate(String),
    #[error("only .zipit, .7z and .zip files can have a password")]
    NoPasswordPossible,
    /// The ending of its name.
    #[error("a .{0} file holds a single file. Choose .tar.{0}")]
    SingleFile(&'static str),
    #[error("that would be more than 9,999 parts. Choose larger ones")]
    TooManyParts,
    /// It is taken, or Windows doesn't allow it.
    #[error("{0:?} can't be used as a name here")]
    BadName(String),
    #[error("{0}")]
    CantChange(CantChange),
    #[error("{0}")]
    CantDrain(CantDrain),
    /// Names the folder with what was extracted.
    #[error("this archive is partly extracted, and what was extracted is in {}", .0.display())]
    PartlyExtracted(PathBuf),
    /// A file that was extracted already is missing, or has another size.
    #[error("{} was changed or deleted since it was extracted", .0.display())]
    RestChanged(PathBuf),
    #[error("{} was changed by another program since it was opened", .0.display())]
    ChangedMeanwhile(PathBuf),
    #[error("there is nothing to pack")]
    NothingToPack,
    #[error("compression failed: {0}")]
    Compression(String),
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    pub(crate) fn damaged(what: impl Into<String>) -> Self {
        Error::Damaged(what.into())
    }

    /// Adds the file's path to an I/O error that was raised without one.
    pub(crate) fn at(self, at: &Path) -> Self {
        match self {
            Error::Io { path, source } if path.as_os_str().is_empty() => {
                Error::Io { path: at.to_path_buf(), source }
            }
            other => other,
        }
    }

    /// Says so if this went wrong because `folder`, which held `file`, has disappeared.
    pub(crate) fn or_gone(self, folder: &Path, file: &Path) -> Self {
        match self {
            Error::Io { .. } if !folder.is_dir() => Error::Gone(file.to_path_buf()),
            other => other,
        }
    }
}

/// For readers that don't know their file's path; see [`Error::at`].
impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Error::Io { path: PathBuf::new(), source }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_in_a_folder_that_is_gone_is_that() {
        let dir = tempfile::tempdir().unwrap();
        let problem = || Error::Io { path: "x".into(), source: io::Error::other("odd") };
        let there = dir.path().join("a.zipit");
        assert!(matches!(problem().or_gone(dir.path(), &there), Error::Io { .. }));
        let gone = dir.path().join("usb");
        let file = gone.join("a.zipit");
        assert!(matches!(problem().or_gone(&gone, &file), Error::Gone(path) if path == file));
        assert!(matches!(Error::Cancelled.or_gone(&gone, &file), Error::Cancelled));
    }
}

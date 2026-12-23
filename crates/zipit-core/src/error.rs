use std::io;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("this is not a zipit archive")]
    NotAnArchive,
    #[error("the archive is damaged: {0}")]
    Damaged(String),
    #[error("this archive was made by a newer version of zipit")]
    NewerVersion,
    #[error("{} already exists", .0.display())]
    OutputExists(PathBuf),
    #[error("{} is one of the files to pack; choose another name for the archive", .0.display())]
    OutputIsInput(PathBuf),
    #[error("{} existing files would be overwritten", .0.len())]
    WouldOverwrite(Vec<PathBuf>),
    #[error("not enough free space: {needed} bytes needed, {free} available")]
    NotEnoughSpace { needed: u64, free: u64 },
    #[error("its list of files needs more memory than this PC can spare")]
    NotEnoughMemory,
    #[error("the archive has no file or folder named {0}")]
    NoSuchEntry(String),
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
}

/// For readers that don't know their file's path; see [`Error::at`].
impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Error::Io { path: PathBuf::new(), source }
    }
}

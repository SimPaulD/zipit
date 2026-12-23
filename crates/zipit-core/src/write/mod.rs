//! Creating archives. Each type has a writer that turns the scanned files into bytes;
//! [`pack`](crate::pack) does what is the same for all.

mod aes;
mod deflate;
mod pipeline;
mod seven;
mod zip;
mod zipit;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::Path;

use crate::codec::shrinks;
use crate::scan::Scan;
use crate::{Error, PackOptions, Progress, Result, Skipped};

/// The types zipit creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackKind {
    Zipit,
    Zip,
    SevenZip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    /// This and the rest hold a single file, without its name or with only that.
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl PackKind {
    /// The type that a file with this name should have.
    pub fn from_name(path: &Path) -> Option<Self> {
        const ENDINGS: [(&str, PackKind); 16] = [
            // The longer ones first.
            (".tar.gz", PackKind::TarGz),
            (".tar.bz2", PackKind::TarBz2),
            (".tar.xz", PackKind::TarXz),
            (".tar.zst", PackKind::TarZst),
            (".tgz", PackKind::TarGz),
            (".tbz2", PackKind::TarBz2),
            (".txz", PackKind::TarXz),
            (".tzst", PackKind::TarZst),
            (".zipit", PackKind::Zipit),
            (".zip", PackKind::Zip),
            (".7z", PackKind::SevenZip),
            (".tar", PackKind::Tar),
            (".gz", PackKind::Gz),
            (".bz2", PackKind::Bz2),
            (".xz", PackKind::Xz),
            (".zst", PackKind::Zst),
        ];
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        let has = |ending: &str| name.strip_suffix(ending).is_some_and(|rest| !rest.is_empty());
        ENDINGS.into_iter().find(|(ending, _)| has(ending)).map(|(_, kind)| kind)
    }

    /// Without the dot in front.
    pub fn ending(self) -> &'static str {
        match self {
            Self::Zipit => "zipit",
            Self::Zip => "zip",
            Self::SevenZip => "7z",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::Gz => "gz",
            Self::Bz2 => "bz2",
            Self::Xz => "xz",
            Self::Zst => "zst",
        }
    }

    pub fn can_have_password(self) -> bool {
        matches!(self, Self::Zipit | Self::Zip | Self::SevenZip)
    }

    /// Whether it is one compressed file, not an archive with names in it.
    pub fn is_single(self) -> bool {
        matches!(self, Self::Gz | Self::Bz2 | Self::Xz | Self::Zst)
    }
}

/// The unfinished archive.
pub(crate) trait Target: Write + Seek + Send {
    /// Takes away everything after `len`, and goes on there.
    fn cut(&mut self, len: u64) -> io::Result<()>;
}

/// What a writer has put into the archive.
#[derive(Debug, Default)]
pub(crate) struct Written {
    /// Files, folders and links.
    pub entries: u64,
    pub files: u64,
    pub raw_bytes: u64,
    pub skipped: Vec<Skipped>,
    /// Whether some of `skipped` could have been packed if Windows had let us read it.
    pub unreadable: bool,
}

impl Written {
    fn new(scan: &mut Scan) -> Self {
        let skipped = std::mem::take(&mut scan.skipped);
        Self { skipped, unreadable: scan.unreadable, ..Default::default() }
    }

    /// Without a size, it is a folder or a link.
    fn add(&mut self, file_size: Option<u64>) {
        self.entries += 1;
        self.files += u64::from(file_size.is_some());
        self.raw_bytes += file_size.unwrap_or(0);
    }

    fn unreadable(&mut self, skipped: Skipped) {
        self.unreadable = true;
        self.skipped.push(skipped);
    }
}

pub(crate) fn write(
    scan: Scan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    match opts.kind {
        PackKind::Zipit => zipit::write(scan, out, opts, progress),
        PackKind::Zip => zip::write(scan, out, opts, progress),
        PackKind::SevenZip => seven::write(scan, out, opts, progress),
        kind => Err(Error::CantCreate(kind.ending().to_owned())),
    }
}

const GREW: &str = "it grew while it was being packed";

/// Adds the content of a file that should be much smaller than `most` bytes.
fn read_all(path: &Path, most: u64, content: &mut Vec<u8>) -> io::Result<()> {
    let start = content.len();
    let read = File::open(path).and_then(|file| file.take(most).read_to_end(content));
    let read = match read {
        Ok(n) if n as u64 == most => Err(io::Error::other(GREW)),
        read => read.map(|_| ()),
    };
    read.inspect_err(|_| content.truncate(start))
}

/// Looks at samples from everywhere in the file.
fn seems_to_shrink(file: &File, size: u64) -> io::Result<bool> {
    const SAMPLES: u64 = 16;
    const SAMPLE: usize = 32 << 10;
    let mut samples = vec![0; SAMPLES as usize * SAMPLE];
    let mut len = 0;
    for i in 0..SAMPLES {
        len += file.seek_read(&mut samples[len..][..SAMPLE], size / SAMPLES * i)?;
    }
    // Reading at a place has moved the file's own one.
    (&mut &*file).seek(SeekFrom::Start(0))?;
    Ok(shrinks(&samples[..len]).unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_says_which_type() {
        use PackKind::*;
        for (name, kind) in [
            ("a.zipit", Zipit),
            ("a.ZIP", Zip),
            ("My Game v1.2.7z", SevenZip),
            ("a.tar", Tar),
            ("a.tar.gz", TarGz),
            ("a.tgz", TarGz),
            ("a.Tar.Bz2", TarBz2),
            ("a.tar.xz", TarXz),
            ("a.tar.zst", TarZst),
            ("a.txt.gz", Gz),
            ("a.bz2", Bz2),
            ("a.xz", Xz),
            ("a.zst", Zst),
        ] {
            assert_eq!(PackKind::from_name(&Path::new(r"D:\x.y").join(name)), Some(kind), "{name}");
            assert_eq!(PackKind::from_name(Path::new(&format!("a.{}", kind.ending()))), Some(kind));
        }
        for name in ["a", "zip", ".zip", "a.rar", "a.zip.bak", "a.docx", "a.", "a.cbz", "a.001"] {
            assert_eq!(PackKind::from_name(&Path::new(r"D:\x.zip").join(name)), None, "{name}");
        }
    }
}

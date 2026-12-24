//! Creating archives. Each type has a writer that turns the scanned files into bytes;
//! [`pack`](crate::pack) does what is the same for all.

pub(crate) mod aes;
mod deflate;
pub(crate) mod pipeline;
pub(crate) mod seven;
pub(crate) mod split;
pub(crate) mod tar;
pub(crate) mod zip;
pub(crate) mod zipit;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::Path;

use crate::codec::shrinks;
use crate::scan::Scan;
use crate::{Mode, PackOptions, Progress, Result, Skipped};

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
    /// Of the whole archive, if it has no checksums of its own.
    pub hash: Option<blake3::Hash>,
}

impl Written {
    fn new(scan: &mut Scan) -> Self {
        let skipped = std::mem::take(&mut scan.skipped);
        Self { skipped, unreadable: scan.unreadable, ..Default::default() }
    }

    /// Without a size, it is a folder or a link.
    pub fn add(&mut self, file_size: Option<u64>) {
        self.entries += 1;
        self.files += u64::from(file_size.is_some());
        self.raw_bytes += file_size.unwrap_or(0);
    }

    /// Adds what another writer has put into the same archive.
    pub fn include(&mut self, other: Self) {
        self.entries += other.entries;
        self.files += other.files;
        self.raw_bytes += other.raw_bytes;
        self.skipped.extend(other.skipped);
        self.unreadable |= other.unreadable;
        self.hash = other.hash.or(self.hash);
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
        _ => tar::write(scan, out, opts, progress),
    }
}

/// How strong LZMA is, how far back it looks, and how many bytes are packed together.
fn lzma_settings(mode: Mode) -> (u32, u32, u64) {
    match mode {
        Mode::Fast => (1, 16 << 20, 16 << 20),
        Mode::Balanced => (5, 64 << 20, 128 << 20),
        Mode::Max => (9, 64 << 20, 256 << 20),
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
    use crate::format::EntryKind;
    use crate::scan::{ItemKind, ScanItem};
    use crate::{Archive, Password};
    use std::io::Cursor;
    use std::process::Command;

    impl Target for Cursor<Vec<u8>> {
        fn cut(&mut self, len: u64) -> io::Result<()> {
            self.get_mut().truncate(len as usize);
            self.set_position(len);
            Ok(())
        }
    }

    pub fn item(stored: &str, kind: ItemKind) -> ScanItem {
        ScanItem {
            source: env!("CARGO_MANIFEST_DIR").into(),
            stored: stored.into(),
            kind,
            modified_ns: 1_614_834_368_000_000_000,
            readonly: false,
            hidden: false,
        }
    }

    /// What Windows lets this user make on the disk doesn't matter here.
    #[test]
    fn links_are_stored_as_links() {
        let link = |target: &str, is_dir| ItemKind::Link { target: target.into(), is_dir };
        for (kind, password) in
            [(PackKind::Zip, None), (PackKind::Zip, Some("secret")), (PackKind::Tar, None)]
        {
            let items = vec![
                item("folder", ItemKind::Dir),
                item("to folder", link("folder", true)),
                item("folder/up", link("../ünï.txt", false)),
            ];
            let scan = Scan { items, ..Default::default() };
            let mut out = Cursor::new(Vec::new());
            let password = password.map(|text: &str| Password::new(text.into()));
            let opts = PackOptions { kind, password, ..PackOptions::new(Mode::Fast) };
            let written = write(scan, &mut out, &opts, &()).unwrap();
            assert_eq!((written.entries, written.files), (3, 0));
            out.flush().unwrap();
            assert_eq!(out.stream_position().unwrap(), out.get_ref().len() as u64);

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.zip");
            std::fs::write(&path, out.into_inner()).unwrap();
            let archive = Archive::open(&path).unwrap();
            let kinds: Vec<_> = archive.entries().iter().map(|e| e.kind.clone()).collect();
            let link = |target: &str, is_dir| EntryKind::Link { target: target.into(), is_dir };
            let want = [EntryKind::Dir, link("folder", true), link("../ünï.txt", false)];
            assert_eq!(kinds, want);
            let list = Command::new("7z").args(["l", "-slt", "-sccUTF-8"]).arg(&path).output();
            let list = String::from_utf8(list.unwrap().stdout).unwrap();
            assert_eq!(list.matches("lrwxrwxrwx").count(), 2, "{list}");
        }
    }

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

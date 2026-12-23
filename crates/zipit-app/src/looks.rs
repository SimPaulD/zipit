//! Files of an archive that are only looked at. Each gets a folder of its own, from which it
//! is deleted when it isn't needed any more. What other apps save there belongs to the user.

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use std::{io, process};

use serde::{Deserialize, Serialize};
use zipit_core::names::has_archive_name;

/// An app that was just started may not have read its file yet.
const WAIT: Duration = Duration::from_secs(60);

pub struct Looks {
    /// For all windows, of which each has its own folder in it.
    root: PathBuf,
    mine: Option<Mine>,
    count: u32,
}

struct Mine {
    folder: PathBuf,
    /// Nobody else can open it, so it shows other windows that this one is still there.
    _in_use: File,
}

const IN_USE: &str = "in-use";

/// Lies beside the folder of a file, and has its name.
#[derive(Serialize, Deserialize)]
struct Note {
    /// The file's name in the archive.
    file: String,
    /// The folder the archive is in.
    from: PathBuf,
}

impl Note {
    fn path(folder: &Path) -> PathBuf {
        folder.with_extension("note")
    }

    fn read(folder: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(Self::path(folder)).ok()?).ok()
    }
}

/// Where a file that is looked at comes from: the folder its archive is in.
pub fn origin(file: &Path) -> Option<PathBuf> {
    Some(Note::read(file.parent()?)?.from)
}

impl Looks {
    pub fn new(root: PathBuf) -> Self {
        Self { root, mine: None, count: 0 }
    }

    /// A new folder for one file of an archive that is in the folder `from`.
    pub fn folder(&mut self, file: &str, from: &Path) -> io::Result<PathBuf> {
        let note = serde_json::to_vec(&Note { file: file.to_owned(), from: from.to_path_buf() })?;
        let mine = match &self.mine {
            Some(mine) => &mine.folder,
            None => {
                let folder = self.root.join(process::id().to_string());
                fs::create_dir_all(&folder)?;
                let in_use = lock(&folder)?;
                &self.mine.insert(Mine { folder, _in_use: in_use }).folder
            }
        };
        loop {
            self.count += 1;
            let folder = mine.join(self.count.to_string());
            match fs::create_dir(&folder) {
                Ok(()) => {
                    fs::write(Note::path(&folder), note)?;
                    return Ok(folder);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// When the window closes. What is still in use is left for next time.
    pub fn clean(&mut self) {
        self.mine = None;
        clean_old(&self.root);
    }
}

/// Deletes what no window and no other app uses.
pub fn clean_old(root: &Path) {
    clean(root, WAIT);
}

fn lock(folder: &Path) -> io::Result<File> {
    File::options().write(true).create(true).truncate(true).share_mode(0).open(folder.join(IN_USE))
}

/// Problems only mean that something is still in use.
fn clean(root: &Path, wait: Duration) {
    let folders = |path: &Path| fs::read_dir(path).into_iter().flatten().flatten();
    let is_old = |item: &fs::DirEntry| {
        let created = item.metadata().and_then(|about| about.created());
        created.is_ok_and(|time| time.elapsed().is_ok_and(|age| age >= wait))
    };
    for window in folders(root).filter(is_old) {
        let window = window.path();
        let Ok(in_use) = lock(&window) else { continue };
        for one in folders(&window).filter(is_old) {
            if one.file_type().is_ok_and(|kind| kind.is_dir()) {
                delete_copy(&one.path());
            }
        }
        drop(in_use);
        if folders(&window).all(|item| item.file_name() == IN_USE) {
            let _ = fs::remove_file(window.join(IN_USE));
            let _ = fs::remove_dir(&window);
        }
    }
    let _ = fs::remove_dir(root); // only if it is empty
}

/// Deletes the file that zipit put there, and its folders if nothing else is in them.
fn delete_copy(folder: &Path) {
    if let Some(note) = Note::read(folder) {
        let inside = PathBuf::from(note.file.replace('/', r"\"));
        // A hostile name was never extracted, and mustn't lead to the user's files now.
        if inside.components().all(|part| matches!(part, Component::Normal(_))) {
            let short = Path::new(inside.file_name().unwrap_or_default());
            for path in [short, &inside].map(|name| folder.join(name)) {
                // If it can be changed now, somebody did that to keep it.
                let is_copy =
                    |about: fs::Metadata| about.is_file() && about.permissions().readonly();
                if fs::symlink_metadata(&path).is_ok_and(is_copy) && fs::remove_file(&path).is_err()
                {
                    return; // still in use
                }
            }
            for parent in inside.ancestors().skip(1).filter(|at| !at.as_os_str().is_empty()) {
                let _ = fs::remove_dir(folder.join(parent)); // only if it is empty
            }
        }
    }
    let _ = fs::remove_dir(folder); // only if it is empty
    let _ = fs::remove_file(Note::path(folder));
}

/// Whether a file of this type can only be shown. A list of dangerous types would always have
/// gaps, because every new program can bring some. Office files with macros aren't in here.
pub fn is_harmless(name: &str) -> bool {
    const TYPES: [&str; 84] = [
        // Text
        "txt", "text", "md", "log", "csv", "tsv", "json", "xml", "yaml", "yml", "toml", "ini",
        "cfg", "conf", "nfo", "srt", "vtt", "diff", "patch", "css", "c", "h", "cpp", "hpp", "cs",
        "rs", "sql", // Documents
        "pdf", "epub", "docx", "xlsx", "pptx", "odt", "ods", "odp", "rtf", "html", "htm",
        // Pictures
        "jpg", "jpeg", "jfif", "png", "gif", "bmp", "webp", "tif", "tiff", "heic", "heif", "avif",
        "jxl", "svg", "ico", "psd", "dng", "cr2", "nef", "arw", // Sound
        "mp3", "wav", "flac", "ogg", "oga", "opus", "m4a", "aac", "wma", "mid", "midi", "aiff",
        // Video
        "mp4", "m4v", "mkv", "webm", "avi", "mov", "mpg", "mpeg", "wmv", "flv", "3gp", "mts",
        "m2ts", "ogv",
    ];
    // Windows asks which app should open a file without a type.
    let Some((_, ending)) = name.rsplit_once('.') else { return true };
    TYPES.contains(&&*ending.to_lowercase()) || has_archive_name(Path::new(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        fs::write(&path, "x").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[test]
    fn what_is_in_use_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("looks");
        let mut looks = Looks::new(root.clone());
        assert!(!root.exists());
        let (one, two) = (
            looks.folder("in/ü.txt", dir.path()).unwrap(),
            looks.folder("b.txt", dir.path()).unwrap(),
        );
        assert_ne!(one, two);
        let (one, two) = (write(&one, "ü.txt"), write(&two, "b.txt"));
        // The window is still there.
        clean(&root, Duration::ZERO);
        assert!(one.exists() && two.exists());
        // It was closed, but both apps may still be starting.
        looks.clean();
        assert!(one.exists() && two.exists());
        // One of them keeps its file open.
        let open = File::options().read(true).share_mode(1).open(&two).unwrap();
        clean(&root, Duration::ZERO);
        assert!(!one.parent().unwrap().exists() && two.exists());
        drop(open);
        clean(&root, Duration::ZERO);
        assert!(!root.exists());
        // Nothing is wrong if there is nothing.
        clean(&root, Duration::ZERO);
    }

    #[test]
    fn what_the_user_made_there_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("looks");
        let mut looks = Looks::new(root.clone());
        let folder = looks.folder("a.txt", Path::new(r"D:\from")).unwrap();
        let copy = write(&folder, "a.txt");
        assert_eq!(origin(&copy), Some(r"D:\from".into()));
        assert_eq!(origin(&dir.path().join("a.txt")), None);
        // Two more, of which one was made writable to keep it.
        let kept = looks.folder("kept.txt", dir.path()).unwrap().join("kept.txt");
        fs::write(&kept, "changed").unwrap();
        // This name was refused when it should have been extracted.
        let outside = write(dir.path(), "outside.txt");
        looks.folder("../../../outside.txt", dir.path()).unwrap();
        let mine = folder.join("a - mine.txt");
        fs::write(&mine, "changed").unwrap();
        fs::create_dir(folder.join("inner")).unwrap();
        fs::write(folder.join("inner/b.txt"), "extracted").unwrap();
        looks.clean();
        clean(&root, Duration::ZERO);
        assert!(!copy.exists() && mine.exists() && folder.join("inner/b.txt").exists());
        assert!(kept.exists() && outside.exists());
        zipit_testkit::clear_readonly(dir.path());
    }

    /// Windows uses the numbers of processes again.
    #[test]
    fn an_older_window_may_have_had_the_same_number() {
        let dir = tempfile::tempdir().unwrap();
        let first = Looks::new(dir.path().into()).folder("a.txt", dir.path()).unwrap();
        write(&first, "a.txt");
        let mut looks = Looks::new(dir.path().into());
        let second = looks.folder("a.txt", dir.path()).unwrap();
        assert!(second != first && second.is_dir() && first.join("a.txt").exists());
    }
}

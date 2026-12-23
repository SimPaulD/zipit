//! Files of an archive that are only looked at. Each gets a folder of its own, which is
//! deleted when it isn't needed any more.

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{io, process};

use zipit_core::winfs;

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

impl Looks {
    pub fn new(root: PathBuf) -> Self {
        Self { root, mine: None, count: 0 }
    }

    /// A new folder for one file.
    pub fn folder(&mut self) -> io::Result<PathBuf> {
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
                Ok(()) => return Ok(folder),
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
            let _ = fs::remove_dir_all(one.path());
        }
        drop(in_use);
        let is_left = folders(&window).any(|item| item.file_name() != IN_USE);
        if !is_left {
            let _ = fs::remove_dir_all(&window);
        }
    }
    let _ = fs::remove_dir(root); // only if it is empty
}

/// Whether Windows would run this file instead of showing it.
pub fn is_program(name: &str) -> bool {
    /// Those that Windows' own list doesn't have.
    const MORE: [&str; 14] = [
        "appinstaller",
        "appref-ms",
        "appx",
        "appxbundle",
        "gadget",
        "jar",
        "msix",
        "msixbundle",
        "ps1",
        "psm1",
        "py",
        "pyw",
        "settingcontent-ms",
        "vhdx",
    ];
    let Some((_, ending)) = name.rsplit_once('.') else { return false };
    let ending = ending.to_lowercase();
    MORE.contains(&&*ending) || winfs::is_dangerous(&ending)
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
        let (one, two) = (looks.folder().unwrap(), looks.folder().unwrap());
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

    /// Windows uses the numbers of processes again.
    #[test]
    fn an_older_window_may_have_had_the_same_number() {
        let dir = tempfile::tempdir().unwrap();
        let first = Looks::new(dir.path().into()).folder().unwrap();
        write(&first, "a.txt");
        let mut looks = Looks::new(dir.path().into());
        let second = looks.folder().unwrap();
        assert!(second != first && second.is_dir() && first.join("a.txt").exists());
    }

    #[test]
    fn programs_are_known() {
        for name in [
            "setup.exe",
            "A.EXE",
            "x.bat",
            "x.cmd",
            "x.com",
            "x.ps1",
            "x.vbs",
            "x.js",
            "x.msi",
            "x.scr",
            "x.lnk",
            "x.hta",
            "x.reg",
            "x.jar",
            "x.py",
            "x.wsf",
            "x.cpl",
            "x.url",
            "x.jpg.exe",
        ] {
            assert!(is_program(name), "{name}");
        }
        for name in [
            "a.txt", "a.jpg", "a.pdf", "a.docx", "a.mp4", "a.zip", "a.json", "a.html", "exe",
            "README",
        ] {
            assert!(!is_program(name), "{name}");
        }
    }
}

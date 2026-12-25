//! The only code that creates files in a destination folder.
//!
//! Every archive type hands its data to a [`Sink`], which checks names, never
//! overwrites silently, and cleans up whatever it could not finish.

use std::collections::HashMap;
use std::collections::hash_map::Entry as Slot;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io;
use std::os::windows::fs::{FileExt, symlink_dir, symlink_file};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rayon::prelude::*;

use crate::format::{Entry, EntryKind};
use crate::safe_path::{fold_case, link_stays_inside, safe_join};
use crate::words::count;
use crate::{CantDrain, Error, Progress, Result, Skipped, go_on, winfs};

/// What to do with files that are already in the destination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Existing {
    /// Change nothing and return [`Error::WouldOverwrite`].
    #[default]
    Stop,
    Overwrite,
    Skip,
}

#[derive(Debug, Default)]
pub struct ExtractReport {
    pub files: u64,
    pub bytes: u64,
    /// Files left alone because of [`Existing::Skip`].
    pub kept_existing: u64,
    pub skipped: Vec<Skipped>,
}

/// Writes the files of one archive into one folder.
///
/// A new destination is filled under a temporary name and renamed at the end. In an
/// existing one, each file gets its real name once it is complete. Dropping the sink
/// before [`finish`](Self::finish) removes everything unfinished.
pub struct Sink<'a> {
    entries: &'a [Entry],
    without_top: bool,
    progress: &'a dyn Progress,
    dest: PathBuf,
    /// Where files are written: `dest`, or a temporary folder beside it.
    root: PathBuf,
    /// Tells this run's temporary files apart from any others.
    run: u64,
    web_mark: Option<Vec<u8>>,
    /// The files to write, by entry number.
    targets: Vec<Option<Target>>,
    links: Vec<(usize, Target)>,
    /// Folders that get the date the archive has for them.
    dated_folders: Vec<usize>,
    tree: Tree,
    /// By folder number, whether it was made here.
    made: Vec<bool>,
    /// Folders above the destination that were made here, parents first.
    made_above: Vec<PathBuf>,
    kept_existing: u64,
    skipped: Mutex<Vec<Skipped>>,
    /// Every finished file is safe on the disk, and the first problem stops everything.
    lasting: bool,
    /// Nothing is removed when this is dropped.
    finished: bool,
}

struct Target {
    path: PathBuf,
    size: u64,
    /// The user agreed to replace the file that has this name now.
    replaces: bool,
    state: Mutex<State>,
}

enum State {
    Waiting,
    Open { file: Arc<File>, left: u64 },
    Done,
    Failed,
}

impl<'a> Sink<'a> {
    /// Checks names, conflicts and free space, and only then creates the folders.
    pub fn prepare(
        dest: &Path,
        entries: &'a [Entry],
        wanted: &[usize],
        without_top: bool,
        existing: Existing,
        web_mark: Option<Vec<u8>>,
        progress: &'a dyn Progress,
    ) -> Result<Self> {
        let io_error = |source| Error::Io { path: dest.to_path_buf(), source };
        let dest = &std::path::absolute(dest).map_err(io_error)?;
        let is_new = !dest.is_dir();
        if is_new && dest.symlink_metadata().is_ok() {
            return Err(Error::OutputExists(dest.clone()));
        }

        let Names { tree, mut items, mut listed_folders, mut skipped } =
            Names::of(dest, entries, wanted, without_top, progress)?;
        let mut skip = |path: &str, reason: &str| {
            skipped.push(Skipped { path: path.into(), reason: reason.to_owned() });
        };

        if !is_new {
            let blocked = tree.behind_links(dest, progress)?;
            let is_blocked = |folder: u32| blocked.get(folder as usize) == Some(&true);
            let mut open_to_all = |i: usize, folder: u32| {
                if is_blocked(folder) {
                    skip(&entries[i].path, "a link in the destination is in the way");
                }
                !is_blocked(folder)
            };
            listed_folders.retain(|&(i, folder)| open_to_all(i, folder));
            items.retain(|&(i, folder, ..)| open_to_all(i, folder));
        }

        // (is a folder, size) of whatever is at each path now.
        let mut found: Vec<Option<(bool, u64)>> = vec![None; items.len()];
        if !is_new {
            found = items
                .par_iter()
                .map(|(_, _, path, _)| {
                    go_on(progress)?;
                    Ok(path.symlink_metadata().ok().map(|m| (m.is_dir(), m.len())))
                })
                .collect::<Result<_>>()?;
        }
        if !is_new && existing == Existing::Stop {
            let folders = (0..tree.folders.len()).map(|at| tree.path(dest, at));
            let blocked = folders.filter(|path| path.exists() && !path.is_dir());
            let taken = items.iter().zip(&found).filter(|(_, found)| found.is_some());
            let mut conflicts: Vec<_> =
                taken.map(|((_, _, path, _), _)| path.clone()).chain(blocked).collect();
            if !conflicts.is_empty() {
                conflicts.sort();
                return Err(Error::WouldOverwrite(conflicts));
            }
        }

        let mut targets: Vec<_> = std::iter::repeat_with(|| None).take(entries.len()).collect();
        let mut links = Vec::new();
        let mut kept_existing = 0;
        let (mut needed, mut freed) = (0u64, 0u64);
        for ((i, _, path, size), found) in items.into_iter().zip(found) {
            match found {
                Some(_) if existing == Existing::Skip => {
                    kept_existing += 1;
                    continue;
                }
                Some((true, _)) => {
                    skip(&entries[i].path, "a folder with this name is in the way");
                    continue;
                }
                Some((false, old_size)) => freed = freed.saturating_add(old_size),
                None => {}
            }
            needed = needed.saturating_add(size);
            let state = Mutex::new(State::Waiting);
            let target = Target { path, size, replaces: found.is_some(), state };
            if is_link(&entries[i]) {
                links.push((i, target));
            } else {
                targets[i] = Some(target);
            }
        }
        let needed = needed.saturating_sub(freed);
        let nearest = dest.ancestors().find(|folder| folder.is_dir()).unwrap_or(dest);
        let free = winfs::free_space(nearest).map_err(io_error)?;
        if needed > free {
            return Err(Error::NotEnoughSpace { needed, free });
        }

        let mut sink = Sink {
            entries,
            without_top,
            progress,
            dest: dest.clone(),
            root: dest.clone(),
            run: RandomState::new().build_hasher().finish(),
            web_mark,
            targets,
            links,
            dated_folders: Vec::new(),
            made: vec![false; tree.folders.len() + 1],
            made_above: Vec::new(),
            tree,
            kept_existing,
            skipped: Mutex::new(skipped),
            lasting: false,
            finished: false,
        };
        if is_new {
            sink.create_new_root().map_err(io_error)?;
        }
        let changeable = sink.create_folders(existing)?;
        listed_folders.retain(|&(_, folder)| changeable.get(folder as usize) == Some(&true));
        sink.dated_folders = listed_folders.into_iter().map(|(i, _)| i).collect();
        sink.tree.names = HashMap::new(); // only the folders are needed from here on
        Ok(sink)
    }

    /// Everything in the archive goes into a new folder, which survives a stop once
    /// [`keep`](Self::keep) was called.
    ///
    /// With `part`, goes on in the temporary folder of an earlier run. `left` says how much
    /// of each file wasn't safe yet. That is written again.
    pub(crate) fn lasting(
        dest: &Path,
        part: Option<&Path>,
        entries: &'a [Entry],
        without_top: bool,
        left: &(dyn Fn(usize) -> u64 + Sync),
        web_mark: Option<Vec<u8>>,
        progress: &'a dyn Progress,
    ) -> Result<Self> {
        let io_error = |source| Error::Io { path: dest.to_path_buf(), source };
        let dest = std::path::absolute(dest).map_err(io_error)?;
        let all: Vec<_> = (0..entries.len()).collect();
        let Names { tree, items, listed_folders, skipped } =
            Names::of(&dest, entries, &all, without_top, progress)?;
        if let Some(item) = skipped.into_iter().next() {
            return Err(Error::CantDrain(CantDrain::LeftOut(item)));
        }
        if part.is_none() && dest.symlink_metadata().is_ok() {
            return Err(Error::OutputExists(dest));
        }
        let mut targets: Vec<_> = std::iter::repeat_with(|| None).take(entries.len()).collect();
        let mut links = Vec::new();
        for (i, _, path, size) in items {
            let state = Mutex::new(State::Waiting);
            let target = Target { path, size, replaces: false, state };
            if is_link(&entries[i]) {
                links.push((i, target));
            } else {
                targets[i] = Some(target);
            }
        }
        let mut sink = Sink {
            entries,
            without_top,
            progress,
            root: part.unwrap_or(&dest).to_path_buf(),
            dest,
            run: 0,
            web_mark,
            targets,
            links,
            dated_folders: listed_folders.into_iter().map(|(i, _)| i).collect(),
            made: vec![false; tree.folders.len() + 1],
            made_above: Vec::new(),
            tree,
            kept_existing: 0,
            skipped: Mutex::default(),
            lasting: true,
            finished: part.is_some(),
        };
        match part {
            None => sink.create_new_root().map_err(io_error)?,
            Some(part) => {
                let blocked = sink.tree.behind_links(part, progress)?;
                if let Some(at) = blocked.iter().position(|&blocked| blocked) {
                    return Err(Error::RestChanged(sink.tree.path(part, at - 1)));
                }
            }
        }
        sink.create_folders(Existing::Overwrite)?;
        sink.first_problem()?;
        sink.tree.names = HashMap::new();
        if part.is_some() {
            sink.targets.par_iter().enumerate().try_for_each(|(i, target)| {
                go_on(progress)?;
                let Some(target) = target else { return Result::Ok(()) };
                *lock(&target.state) = sink.state_of(i, target, left(i))?;
                Result::Ok(())
            })?;
        }
        Ok(sink)
    }

    /// What an earlier run left of a file.
    fn state_of(&self, entry: usize, target: &Target, left: u64) -> Result<State> {
        let path = self.temp_path(entry, target);
        let io_error = |source| Error::Io { path: path.clone(), source };
        let there = path.symlink_metadata().ok();
        if left >= target.size {
            if there.is_some_and(|there| there.is_file()) {
                winfs::remove(&path).map_err(io_error)?;
            }
            return Ok(State::Waiting);
        }
        if !there.is_some_and(|there| there.is_file() && there.len() == target.size) {
            return Err(Error::RestChanged(path));
        }
        if left == 0 {
            return Ok(State::Done);
        }
        winfs::make_writable(&path).map_err(io_error)?;
        let file = OpenOptions::new().write(true).open(&path).map_err(io_error)?;
        Ok(State::Open { file: Arc::new(file), left })
    }

    /// Checks that every file is in the folder and has its size.
    pub(crate) fn is_complete(
        dest: &Path,
        entries: &[Entry],
        without_top: bool,
        progress: &dyn Progress,
    ) -> Result<()> {
        for entry in entries {
            go_on(progress)?;
            let Some(size) = entry.file_size() else { continue };
            let path = safe_join(dest, inside(&entry.path, without_top)).map_err(Error::damaged)?;
            if !path.symlink_metadata().is_ok_and(|now| now.is_file() && now.len() == size) {
                return Err(Error::RestChanged(path));
            }
        }
        Ok(())
    }

    /// The folder that is filled.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// From now on, nothing is removed if this is dropped.
    pub(crate) fn keep(&mut self) {
        self.finished = true;
    }

    /// Waits until everything that was written is safe on the disk.
    pub(crate) fn flush(&self) -> Result<()> {
        self.targets.par_iter().enumerate().try_for_each(|(i, target)| {
            let Some(target) = target else { return Ok(()) };
            let file = match &*lock(&target.state) {
                State::Open { file, .. } => Arc::clone(file),
                _ => return Ok(()),
            };
            let path = || self.temp_path(i, target);
            file.sync_all().map_err(|source| Error::Io { path: path(), source })
        })
    }

    /// Whether each file lacks exactly this many bytes.
    pub(crate) fn lacks(&self, left: &(dyn Fn(usize) -> u64 + Sync)) -> bool {
        self.targets.par_iter().enumerate().all(|(i, target)| {
            let Some(target) = target else { return true };
            let now = match &*lock(&target.state) {
                State::Waiting => target.size,
                State::Open { left, .. } => *left,
                State::Done => 0,
                State::Failed => return false,
            };
            now == left(i)
        })
    }

    /// Space that is taken already by data that is written again.
    pub(crate) fn taken_too_early(&self) -> u64 {
        let of = |(i, target): (usize, &Option<Target>)| {
            let target = target.as_ref()?;
            let State::Open { left, .. } = &*lock(&target.state) else { return None };
            let taken = winfs::disk_use(&self.temp_path(i, target)).ok()?;
            Some(taken.saturating_sub(target.size - left))
        };
        self.targets.iter().enumerate().filter_map(of).sum()
    }

    /// Whether Windows lets this user create the links that are in the archive.
    pub(crate) fn try_link(&self, is_allowed: bool) -> Result<()> {
        let Some((i, _)) = self.links.first() else { return Ok(()) };
        let trial = self.root.join(format!(".{:016x}.zipit-part", RandomState::new().hash_one(i)));
        const PRIVILEGE_NOT_HELD: i32 = 1314;
        let refused = || Err(io::Error::from_raw_os_error(PRIVILEGE_NOT_HELD));
        let created = if is_allowed { symlink_file("nothing", &trial) } else { refused() };
        match created {
            Ok(()) => fs::remove_file(&trial).map_err(|source| Error::Io { path: trial, source }),
            Err(e) => {
                let (path, reason) = (self.entries[*i].path.as_str().into(), link_problem(&e));
                Err(Error::CantDrain(CantDrain::LeftOut(Skipped { path, reason })))
            }
        }
    }

    /// Creates what has no data. Afterwards only the folder's name is missing.
    pub(crate) fn finish_lasting(mut self) -> Result<ExtractReport> {
        let report = self.create_the_rest()?;
        self.first_problem()?;
        self.finished = true;
        Ok(report)
    }

    fn first_problem(&self) -> Result<()> {
        let skipped = lock(&self.skipped);
        let Some(Skipped { path, reason }) = skipped.first() else { return Ok(()) };
        let source = io::Error::other(reason.clone());
        Err(Error::Io { path: self.root.join(path), source })
    }

    /// Whether this entry's data should be written.
    pub fn wants(&self, entry: usize) -> bool {
        self.target(entry).is_some()
    }

    /// Writes one part of a file. Parts may come from many threads and in any order,
    /// but must not overlap.
    ///
    /// A problem with this file alone is noted for the report. An error means that
    /// going on is pointless, for example because the drive is full.
    pub fn write_at(&self, entry: usize, offset: u64, data: &[u8]) -> Result<()> {
        let Some(target) = self.target(entry) else { return Ok(()) };
        let len = data.len() as u64;
        if offset.checked_add(len).is_none_or(|end| end > target.size) {
            return Err(self.too_much_data(entry));
        }
        let file = {
            let mut state = lock(&target.state);
            match &*state {
                State::Done | State::Failed => return Ok(()),
                State::Open { file, .. } => Arc::clone(file),
                State::Waiting => match self.create_file(entry, target, len) {
                    Ok(file) => {
                        let file = Arc::new(file);
                        *state = State::Open { file: Arc::clone(&file), left: target.size };
                        file
                    }
                    Err(e) => {
                        drop(state);
                        return self.failed(entry, e);
                    }
                },
            }
        };
        let written = write_all_at(&file, data, offset);
        // Closed before the part is counted, so that whoever completes the file holds
        // the only handle. A later close could change the file's date.
        drop(file);
        if let Err(e) = written {
            return self.failed(entry, e);
        }

        let mut state = lock(&target.state);
        let State::Open { left, .. } = &mut *state else { return Ok(()) };
        match left.checked_sub(len) {
            None => {
                drop(state);
                return Err(self.too_much_data(entry));
            }
            Some(0) => {}
            Some(rest) => {
                *left = rest;
                return Ok(());
            }
        }
        let State::Open { file, .. } = std::mem::replace(&mut *state, State::Done) else {
            return Ok(());
        };
        drop(state);
        match self.complete(entry, target, &file) {
            Ok(()) => Ok(()),
            Err(e) => self.failed(entry, e),
        }
    }

    /// Gives up on one file and removes what was written of it.
    pub fn fail(&self, entry: usize, reason: &str) {
        let Some(target) = self.target(entry) else { return };
        let before = std::mem::replace(&mut *lock(&target.state), State::Failed);
        if !matches!(before, State::Failed) {
            if !matches!(before, State::Waiting) && !self.lasting {
                // If this fails too, the temporary name shows that it is unfinished.
                let _ = fs::remove_file(self.temp_path(entry, target));
            }
            self.skip(&self.entries[entry].path, reason);
        }
    }

    /// Creates empty files and links, sets folder dates, and gives a new destination
    /// its name.
    pub fn finish(mut self) -> Result<ExtractReport> {
        let mut report = self.create_the_rest()?;
        if !self.root.is_dir() {
            return Err(Error::Gone(self.dest.clone()));
        }
        // From here on nothing is unfinished, whatever happens to the name.
        self.finished = true;
        report.skipped = std::mem::take(&mut *lock(&self.skipped));
        report.skipped.sort_by(|a, b| a.path.cmp(&b.path));
        if self.root != self.dest {
            let rename = || winfs::rename_new(&self.root, &self.dest);
            winfs::patiently(Duration::from_secs(5), rename).map_err(|e| Error::Io {
                path: self.root.clone(),
                source: io::Error::new(
                    e.kind(),
                    format!(
                        "{} extracted here, but the folder could not be renamed to {}: {e}",
                        match report.skipped.len() as u64 {
                            0 => "everything was".to_owned(),
                            n => format!("all but {} were", count(n, "item")),
                        },
                        self.dest.display()
                    ),
                ),
            })?;
        }
        Ok(report)
    }

    /// Empty files, links and the dates of folders.
    fn create_the_rest(&self) -> Result<ExtractReport> {
        let mut report = ExtractReport { kept_existing: self.kept_existing, ..Default::default() };
        for (i, target) in self.targets.iter().enumerate() {
            go_on(self.progress)?;
            let Some(target) = target else { continue };
            if target.size == 0 && matches!(*lock(&target.state), State::Waiting) {
                let created = self.create_file(i, target, 0).and_then(|file| {
                    // Only now is there a file to remove if something goes wrong.
                    *lock(&target.state) = State::Done;
                    self.complete(i, target, &Arc::new(file))
                });
                if let Err(e) = created {
                    self.failed(i, e)?;
                }
            }
            if matches!(*lock(&target.state), State::Done) {
                report.files += 1;
                report.bytes += target.size;
            } else {
                self.fail(i, "part of its data is missing");
            }
        }
        for (i, target) in &self.links {
            go_on(self.progress)?;
            if let Err(e) = self.create_link(*i, target) {
                self.skip(&self.entries[*i].path, &link_problem(&e));
            }
        }
        for &i in &self.dated_folders {
            go_on(self.progress)?;
            let folder = &self.entries[i];
            let path = match inside(&folder.path, self.without_top) {
                "" => Ok(self.root.clone()),
                name => safe_join(&self.root, name),
            };
            if let Ok(path) = path {
                // FAT drives can't store every date. That's no reason to fail.
                let _ = winfs::set_folder_date_and_flags(
                    &path,
                    folder.modified_ns,
                    folder.readonly,
                    folder.hidden,
                );
            }
        }
        Ok(report)
    }

    fn target(&self, entry: usize) -> Option<&Target> {
        self.targets.get(entry)?.as_ref()
    }

    fn skip(&self, path: &str, reason: &str) {
        lock(&self.skipped).push(Skipped { path: path.into(), reason: reason.to_owned() });
    }

    fn too_much_data(&self, entry: usize) -> Error {
        self.fail(entry, "it has more data than its size says");
        Error::damaged(format!("{} has more data than its size says", self.entries[entry].path))
    }

    /// A drive that is full or gone stops everything; other problems only concern this file.
    fn failed(&self, entry: usize, e: io::Error) -> Result<()> {
        if self.lasting {
            let path = self.target(entry).map(|target| self.temp_path(entry, target));
            return Err(Error::Io { path: path.unwrap_or_default(), source: e });
        }
        self.fail(entry, &e.to_string());
        if e.kind() == io::ErrorKind::StorageFull {
            return Err(Error::Io { path: self.dest.clone(), source: e });
        }
        if !self.root.is_dir() {
            return Err(Error::Gone(self.dest.clone()));
        }
        Ok(())
    }

    fn create_new_root(&mut self) -> io::Result<()> {
        let missing = self.dest.ancestors().skip(1).take_while(|folder| !folder.exists());
        let missing: Vec<_> = missing.map(Path::to_path_buf).collect();
        for folder in missing.into_iter().rev() {
            fs::create_dir(&folder)?;
            self.made_above.push(folder);
        }
        for n in 1.. {
            let mut name = OsString::from(&self.dest);
            name.push(if n == 1 { ".zipit-part".to_owned() } else { format!("-{n}.zipit-part") });
            match fs::create_dir(&name) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
                Ok(()) => {
                    self.root = name.into();
                    break;
                }
            }
        }
        Ok(())
    }

    /// Returns, by folder number, whose dates may be changed: new folders, and with
    /// [`Existing::Overwrite`] also those that were there.
    fn create_folders(&mut self, existing: Existing) -> Result<Vec<bool>> {
        let mut changeable = vec![false; self.made.len()];
        changeable[TOP as usize] = self.root != self.dest || existing == Existing::Overwrite;
        for at in 0..self.tree.folders.len() {
            go_on(self.progress)?;
            let path = self.tree.path(&self.root, at);
            let problem = match fs::create_dir(&path) {
                Ok(()) => {
                    self.made[at + 1] = true;
                    changeable[at + 1] = true;
                    continue;
                }
                // Also true for links, which are reported already.
                Err(_) if path.is_dir() => {
                    changeable[at + 1] = existing == Existing::Overwrite;
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    "a file with this name is in the way".to_owned()
                }
                Err(e) => e.to_string(),
            };
            let name = self.tree.path(Path::new(""), at);
            lock(&self.skipped).push(Skipped { path: name, reason: problem });
        }
        Ok(changeable)
    }

    /// The name a file has until it is complete.
    fn temp_path(&self, entry: usize, target: &Target) -> PathBuf {
        if self.root == self.dest {
            // Short, so that it fits wherever the real name fits.
            target.path.with_file_name(format!(".{:016x}-{entry}.zipit-part", self.run))
        } else {
            // The whole folder is temporary, so the file can have its own name.
            self.root.join(target.path.strip_prefix(&self.dest).unwrap_or(&target.path))
        }
    }

    fn create_file(&self, entry: usize, target: &Target, first_part: u64) -> io::Result<File> {
        let path = self.temp_path(entry, target);
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        let give_size = || {
            if self.lasting {
                // Otherwise it would take all its space at once.
                winfs::make_sparse(&file, true)?;
            }
            file.set_len(target.size)
        };
        if first_part < target.size
            && let Err(e) = give_size()
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(file)
    }

    /// Adds the date, flags and web mark, and moves the file to its real name.
    fn complete(&self, entry: usize, target: &Target, file: &Arc<File>) -> io::Result<()> {
        let temp = self.temp_path(entry, target);
        // Neither step may cost the user the file: FAT drives, for example, can't store
        // web marks or every date.
        if let Some(mark) = &self.web_mark {
            let _ = winfs::write_web_mark(&temp, mark);
        }
        let entry = &self.entries[entry];
        if self.lasting {
            // Now that it has no holes, it can be a file like any other.
            let _ = winfs::make_sparse(file, false);
        }
        let _ = winfs::set_date_and_flags(file, entry.modified_ns, entry.readonly, entry.hidden);
        if self.lasting {
            file.sync_all()?;
        }
        self.move_into_place(&temp, target)
    }

    fn move_into_place(&self, temp: &Path, target: &Target) -> io::Result<()> {
        const PATIENCE: Duration = Duration::from_millis(200);
        if self.root != self.dest {
            Ok(())
        } else if target.replaces {
            winfs::patiently(PATIENCE, || winfs::replace(temp, &target.path))
        } else {
            winfs::patiently(PATIENCE, || winfs::rename_new(temp, &target.path))
        }
    }

    fn create_link(&self, entry: usize, target: &Target) -> io::Result<()> {
        let EntryKind::Link { target: to, is_dir } = &self.entries[entry].kind else {
            return Ok(());
        };
        let to = to.replace('/', r"\");
        let temp = self.temp_path(entry, target);
        if self.lasting && temp.is_symlink() {
            // From a run that was stopped at the very end.
            if *is_dir { fs::remove_dir(&temp)? } else { fs::remove_file(&temp)? }
        }
        if *is_dir {
            symlink_dir(to, &temp)?
        } else {
            symlink_file(to, &temp)?
        }
        self.move_into_place(&temp, target).inspect_err(|_| {
            let _ = if *is_dir { fs::remove_dir(&temp) } else { fs::remove_file(&temp) };
        })
    }
}

impl Drop for Sink<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Nothing more can be done if a step fails; the names show what is unfinished.
        for (i, target) in self.targets.iter().enumerate() {
            let Some(target) = target else { continue };
            let state = std::mem::replace(&mut *lock(&target.state), State::Failed);
            if matches!(state, State::Open { .. }) {
                drop(state);
                let _ = fs::remove_file(self.temp_path(i, target));
            }
        }
        if self.root != self.dest {
            let _ = winfs::patiently(Duration::from_secs(1), || fs::remove_dir_all(&self.root));
        } else {
            for at in (0..self.tree.folders.len()).rev().filter(|&at| self.made[at + 1]) {
                let _ = fs::remove_dir(self.tree.path(&self.root, at)); // only if it is empty
            }
        }
        for folder in self.made_above.iter().rev() {
            let _ = fs::remove_dir(folder); // only if it is empty
        }
    }
}

/// Where everything goes, as far as the names allow it.
#[derive(Default)]
struct Names {
    tree: Tree,
    /// The files, and then the links: entry number, folder number, path and size.
    items: Vec<(usize, u32, PathBuf, u64)>,
    /// Entry number and folder number.
    listed_folders: Vec<(usize, u32)>,
    skipped: Vec<Skipped>,
}

impl Names {
    fn of(
        dest: &Path,
        entries: &[Entry],
        wanted: &[usize],
        without_top: bool,
        progress: &dyn Progress,
    ) -> Result<Self> {
        let most_folders = winfs::total_ram() / 8 / FOLDER_MEMORY;
        let Names { mut tree, mut items, mut listed_folders, mut skipped } = Names::default();
        // Links come last, so that nothing is ever written through one.
        let wanted = || wanted.iter().filter_map(|&i| Some((i, entries.get(i)?)));
        let ordered =
            wanted().filter(|(_, e)| !is_link(e)).chain(wanted().filter(|(_, e)| is_link(e)));
        for (i, entry) in ordered {
            go_on(progress)?;
            let name = inside(&entry.path, without_top);
            if name.is_empty() && matches!(entry.kind, EntryKind::Dir) {
                listed_folders.push((i, TOP));
                continue;
            }
            let added = safe_join(dest, name).and_then(|path| match &entry.kind {
                EntryKind::Dir => {
                    listed_folders.push((i, tree.add_folder(name)?));
                    Ok(())
                }
                EntryKind::Link { target, .. } if !link_stays_inside(name, target) => {
                    Err("the link points outside the folder")
                }
                EntryKind::Link { .. } => {
                    let folder = tree.add_item(name)?;
                    items.push((i, folder, path, 0));
                    Ok(())
                }
                EntryKind::File { size, .. } => {
                    let folder = tree.add_item(name)?;
                    items.push((i, folder, path, *size));
                    Ok(())
                }
            });
            if let Err(reason) = added {
                skipped.push(Skipped { path: (&entry.path).into(), reason: reason.to_owned() });
            }
            if tree.folders.len() as u64 > most_folders {
                return Err(Error::NotEnoughMemory);
            }
        }
        Ok(Self { tree, items, listed_folders, skipped })
    }
}

fn is_link(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::Link { .. })
}

/// The first item that can't be extracted because of its name.
pub(crate) fn first_problem(
    dest: &Path,
    entries: &[Entry],
    without_top: bool,
) -> Result<Option<Skipped>> {
    let all: Vec<_> = (0..entries.len()).collect();
    Ok(Names::of(dest, entries, &all, without_top, &())?.skipped.into_iter().next())
}

/// About how many bytes a folder takes in a [`Tree`]. One name can bring a thousand.
const FOLDER_MEMORY: u64 = 200;
/// The number of the destination itself in a [`Tree`]; its first folder is 1.
const TOP: u32 = 0;

/// The names to create, compared the way Windows does.
///
/// Folders are stored by parent instead of by path, because the paths of a deeply
/// nested hostile archive would fill the memory.
#[derive(Default)]
struct Tree {
    /// Folder numbers, or `None` for files and links.
    names: HashMap<(u32, String), Option<u32>>,
    /// The parent and name of each folder, parents first.
    folders: Vec<(u32, String)>,
}

impl Tree {
    fn add_folder(&mut self, path: &str) -> std::result::Result<u32, &'static str> {
        let mut at = TOP;
        for part in path.split('/') {
            at = match self.names.entry((at, fold_case(part))) {
                Slot::Occupied(slot) => slot.get().ok_or("a file has the name of its folder")?,
                Slot::Vacant(slot) => {
                    self.folders.push((at, part.to_owned()));
                    let number = self.folders.len() as u32;
                    slot.insert(Some(number));
                    number
                }
            };
        }
        Ok(at)
    }

    /// Returns the number of the folder it goes into.
    fn add_item(&mut self, path: &str) -> std::result::Result<u32, &'static str> {
        let (at, name) = match path.rsplit_once('/') {
            Some((folder, name)) => (self.add_folder(folder)?, name),
            None => (TOP, path),
        };
        match self.names.entry((at, fold_case(name))) {
            Slot::Occupied(_) => Err("another item already has this name"),
            Slot::Vacant(slot) => {
                slot.insert(None);
                Ok(at)
            }
        }
    }

    /// Finds, by folder number, the folders that are links in `root`, or behind one.
    /// They could lead anywhere, so nothing may be written there.
    fn behind_links(&self, root: &Path, progress: &dyn Progress) -> Result<Vec<bool>> {
        let mut blocked = vec![false; self.folders.len() + 1];
        for (at, (parent, _)) in self.folders.iter().enumerate() {
            go_on(progress)?;
            blocked[at + 1] = blocked[*parent as usize] || self.path(root, at).is_symlink();
        }
        Ok(blocked)
    }

    /// The path of the folder at `index` in `folders`.
    fn path(&self, root: &Path, index: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut next = self.folders.get(index);
        while let Some((parent, name)) = next {
            parts.push(name);
            next = (*parent != TOP).then(|| self.folders.get(*parent as usize - 1)).flatten();
        }
        let mut path = root.to_path_buf();
        path.extend(parts.into_iter().rev());
        path
    }
}

/// The name of an item in the destination. It is empty for a top folder that is left out.
fn inside(path: &str, without_top: bool) -> &str {
    if without_top { path.split_once('/').map_or("", |(_, name)| name) } else { path }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        let n = file.seek_write(data, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = data.get(n..).unwrap_or_default();
        offset += n as u64;
    }
    Ok(())
}

fn link_problem(e: &io::Error) -> String {
    const PRIVILEGE_NOT_HELD: i32 = 1314;
    if e.raw_os_error() == Some(PRIVILEGE_NOT_HELD) {
        "Windows only allows links in Developer Mode or for administrators".to_owned()
    } else {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::format::{Entry, EntryKind};
    use crate::testing::CancelAt;
    use crate::winfs;
    use std::fs;
    use std::os::windows::fs::MetadataExt;
    use std::path::Path;

    fn prepare<'a>(
        dest: &Path,
        entries: &'a [Entry],
        wanted: &[usize],
        existing: Existing,
        web_mark: Option<Vec<u8>>,
        progress: &'a dyn Progress,
    ) -> Result<Sink<'a>> {
        Sink::prepare(dest, entries, wanted, false, existing, web_mark, progress)
    }

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: path.into(),
            kind,
            modified_ns: 1_000_000_000_000_000_000,
            readonly: false,
            hidden: false,
        }
    }

    fn file(path: &str, size: u64) -> Entry {
        entry(path, EntryKind::File { size, runs: vec![] })
    }

    fn all(entries: &[Entry]) -> Vec<usize> {
        (0..entries.len()).collect()
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = walkdir::WalkDir::new(dir)
            .min_depth(1)
            .into_iter()
            .map(|e| e.unwrap().path().strip_prefix(dir).unwrap().display().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn unsafe_entries_are_listed_and_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let entries =
            [file("../x", 1), file("CON", 1), file("A.txt", 1), file("a.txt", 1), file("ok/b", 1)];
        let sink =
            prepare(&dir.path().join("out"), &entries, &all(&entries), Existing::Stop, None, &())
                .unwrap();
        let wanted: Vec<_> = (0..5).filter(|&i| sink.wants(i)).collect();
        assert_eq!(wanted, [2, 4]);
        for i in wanted {
            sink.write_at(i, 0, b"1").unwrap();
        }
        let skipped = sink.finish().unwrap().skipped;
        assert_eq!(skipped.len(), 3);
        assert_eq!(listing(dir.path()), ["out", r"out\A.txt", r"out\ok", r"out\ok\b"]);
    }

    /// Someone else creates the folder during the work.
    #[test]
    fn if_the_name_is_taken_the_message_says_what_is_missing() {
        for (bad, says) in [(0, "everything was"), (1, "all but 1 item"), (2, "all but 2 items")] {
            let dir = tempfile::tempdir().unwrap();
            let entries = [file("a", 1), file("b", 1), file("c", 1)];
            let dest = dir.path().join("out");
            let wanted = all(&entries);
            let sink = prepare(&dest, &entries, &wanted, Existing::Stop, None, &()).unwrap();
            for i in 0..3 {
                if i < bad {
                    sink.fail(i, "damaged");
                } else {
                    sink.write_at(i, 0, b"1").unwrap();
                }
            }
            fs::write(&dest, "").unwrap();
            let problem = sink.finish().unwrap_err().to_string();
            assert!(problem.contains(says), "{problem}");
            assert_eq!(listing(&dir.path().join("out.zipit-part")).len(), 3 - bad);
        }
    }

    #[test]
    fn a_file_used_as_a_folder_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("a", 1), file("a/b", 1)];
        let sink =
            prepare(&dir.path().join("out"), &entries, &all(&entries), Existing::Stop, None, &())
                .unwrap();
        for i in (0..2).filter(|&i| sink.wants(i)) {
            sink.write_at(i, 0, b"1").unwrap();
        }
        assert_eq!(sink.finish().unwrap().skipped.len(), 1);
    }

    #[test]
    fn too_little_space_is_reported_first() {
        let dir = tempfile::tempdir().unwrap();
        for sizes in [vec![u64::MAX / 4], vec![u64::MAX, u64::MAX]] {
            let entries: Vec<_> =
                sizes.iter().enumerate().map(|(i, &s)| file(&format!("f{i}"), s)).collect();
            let sink = prepare(
                &dir.path().join("out"),
                &entries,
                &all(&entries),
                Existing::Stop,
                None,
                &(),
            );
            assert!(matches!(sink.err(), Some(Error::NotEnoughSpace { .. })));
            assert!(listing(dir.path()).is_empty());
        }
    }

    #[test]
    fn writing_past_the_declared_size_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("a", 10)];
        for (offset, len) in [(0, 11), (8, 3), (u64::MAX, 2)] {
            let out = dir.path().join("out");
            let sink = prepare(&out, &entries, &[0], Existing::Stop, None, &()).unwrap();
            assert!(matches!(sink.write_at(0, offset, &vec![1; len]), Err(Error::Damaged(_))));
            drop(sink);
            assert!(listing(dir.path()).is_empty());
        }
    }

    #[test]
    fn a_file_with_missing_data_is_reported_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("whole", 4), file("part", 4), file("empty", 0), file("failed", 4)];
        let out = dir.path().join("out");
        let sink = prepare(&out, &entries, &all(&entries), Existing::Stop, None, &()).unwrap();
        sink.write_at(0, 0, b"1234").unwrap();
        sink.write_at(1, 0, b"12").unwrap();
        sink.write_at(3, 0, b"12").unwrap();
        sink.fail(3, "block is damaged");
        let skipped = sink.finish().unwrap().skipped;
        let mut names: Vec<_> = skipped.iter().map(|s| s.path.display().to_string()).collect();
        names.sort();
        assert_eq!(names, ["failed", "part"]);
        assert_eq!(listing(&out), ["empty", "whole"]);
    }

    #[test]
    fn an_empty_file_that_cannot_be_created_harms_no_other_file() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("empty", 0)];
        let sink =
            prepare(&dir.path().join("out"), &entries, &[0], Existing::Stop, None, &()).unwrap();
        // Two names can mean the same file, for example a short name like LONGNA~1.TXT.
        fs::write(sink.root.join("empty"), "another file").unwrap();
        let report = sink.finish().unwrap();
        assert_eq!((report.files, report.skipped.len()), (0, 1));
        assert_eq!(fs::read(dir.path().join("out/empty")).unwrap(), b"another file");
    }

    #[test]
    fn folders_and_files_that_were_there_keep_their_dates_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, note) = (dir.path().join("folder"), dir.path().join("note"));
        fs::create_dir(&folder).unwrap();
        fs::write(&note, "mine").unwrap();
        let state = |path: &Path| {
            let meta = fs::metadata(path).unwrap();
            (meta.modified().unwrap(), meta.file_attributes())
        };
        let before = (state(&folder), state(&note));
        let mut entries = ["folder", "note", "new"].map(|name| entry(name, EntryKind::Dir));
        entries.iter_mut().for_each(|e| e.hidden = true);
        for (existing, kept) in [(Existing::Skip, true), (Existing::Overwrite, false)] {
            let sink = prepare(dir.path(), &entries, &[0, 1, 2], existing, None, &()).unwrap();
            sink.finish().unwrap();
            assert_eq!(state(&folder) == before.0, kept, "{existing:?}");
            assert_eq!(state(&note), before.1, "{existing:?}");
        }
        let (date, flags) = state(&dir.path().join("new"));
        assert_eq!(date, std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000));
        assert_ne!(flags & winfs::HIDDEN, 0);
    }

    #[test]
    fn nothing_is_written_through_a_link_that_was_there() {
        for existing in [Existing::Stop, Existing::Skip, Existing::Overwrite] {
            let dir = tempfile::tempdir().unwrap();
            let (out, elsewhere) = (dir.path().join("out"), dir.path().join("elsewhere"));
            fs::create_dir(&out).unwrap();
            fs::create_dir_all(elsewhere.join("sub")).unwrap();
            fs::write(elsewhere.join("a"), "mine").unwrap();
            zipit_testkit::junction(&out.join("jump"), &elsewhere);
            let entries = [
                entry("jump", EntryKind::Dir),
                file("jump/a", 1),
                file("jump/sub/b", 1),
                file("jump/empty", 0),
                file("c", 1),
            ];
            let sink = prepare(&out, &entries, &all(&entries), existing, None, &()).unwrap();
            for i in [1, 2, 4].into_iter().filter(|&i| sink.wants(i)) {
                sink.write_at(i, 0, b"1").unwrap();
            }
            let report = sink.finish().unwrap();
            assert_eq!((report.files, report.skipped.len()), (1, 4), "{:?}", report.skipped);
            assert_eq!(listing(&elsewhere), ["a", "sub"]);
            assert_eq!(fs::read(elsewhere.join("a")).unwrap(), b"mine");
        }
    }

    #[test]
    fn every_step_can_be_cancelled() {
        let folders: Vec<_> =
            (0..100).map(|i| entry(&format!("folder {i}"), EntryKind::Dir)).collect();
        let files: Vec<_> = (0..100).map(|i| file(&format!("empty {i}"), 0)).collect();
        // Checking names, creating folders or files, and setting the dates of folders.
        for (entries, call) in [(&folders, 20), (&folders, 150), (&files, 150), (&folders, 250)] {
            let dir = tempfile::tempdir().unwrap();
            let progress = CancelAt::call(call);
            let result = prepare(
                &dir.path().join("out"),
                entries,
                &all(entries),
                Existing::Stop,
                None,
                &progress,
            )
            .and_then(Sink::finish);
            assert!(matches!(result, Err(Error::Cancelled)), "call {call}");
            assert!(listing(dir.path()).is_empty(), "call {call}");
        }
    }

    #[test]
    fn many_threads_can_fill_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let entries = [file("big", 64_000)];
        let sink = prepare(&out, &entries, &[0], Existing::Stop, None, &()).unwrap();
        std::thread::scope(|s| {
            for part in 0..64u64 {
                let sink = &sink;
                s.spawn(move || sink.write_at(0, part * 1000, &[part as u8; 1000]).unwrap());
            }
        });
        assert!(sink.finish().unwrap().skipped.is_empty());
        let want: Vec<u8> = (0..64u8).flat_map(|p| [p; 1000]).collect();
        assert!(fs::read(out.join("big")).unwrap() == want);
    }

    #[test]
    fn dropping_keeps_finished_files_in_an_existing_folder_and_nothing_in_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        fs::create_dir(&old).unwrap();
        fs::write(old.join("mine"), "mine").unwrap();
        let mut entries = [file("done", 1), file("half", 2), file("new folder/half", 2)];
        entries[0].readonly = true;
        for out in [&old, &new] {
            let sink = prepare(out, &entries, &[0, 1, 2], Existing::Stop, None, &()).unwrap();
            for i in 0..3 {
                sink.write_at(i, 0, b"1").unwrap();
            }
        }
        assert_eq!(listing(dir.path()), ["old", r"old\done", r"old\mine"]);
        zipit_testkit::clear_readonly(dir.path());
    }

    #[test]
    fn a_file_that_appears_meanwhile_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("a", 1)];
        for existing in [Existing::Stop, Existing::Skip, Existing::Overwrite] {
            let out = dir.path().join(format!("{existing:?}"));
            fs::create_dir(&out).unwrap();
            let sink = prepare(&out, &entries, &[0], existing, None, &()).unwrap();
            fs::write(out.join("a"), "mine").unwrap();
            sink.write_at(0, 0, b"1").unwrap();
            let report = sink.finish().unwrap();
            assert_eq!((report.files, report.skipped.len()), (0, 1));
            assert_eq!(listing(&out), ["a"]);
            assert_eq!(fs::read(out.join("a")).unwrap(), b"mine");
        }
    }

    #[test]
    fn a_destination_that_appears_meanwhile_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let entries = [file("a", 1)];
        let sink = prepare(&out, &entries, &[0], Existing::Stop, None, &()).unwrap();
        fs::create_dir(&out).unwrap();
        sink.write_at(0, 0, b"1").unwrap();
        // Finished work isn't thrown away: the error names the folder that has it.
        let Err(Error::Io { path, .. }) = sink.finish() else { panic!("expected an error") };
        assert_eq!(fs::read(path.join("a")).unwrap(), b"1");
        assert!(listing(&out).is_empty());
    }

    #[test]
    fn items_in_the_way_are_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let entries = [file("folder", 1), entry("file", EntryKind::Dir), file("file/x", 1)];
        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join("file"), "mine").unwrap();
        let stop = prepare(dir.path(), &entries, &all(&entries), Existing::Stop, None, &());
        assert!(matches!(stop.err(), Some(Error::WouldOverwrite(p)) if p.len() == 2));
        let sink =
            prepare(dir.path(), &entries, &all(&entries), Existing::Overwrite, None, &()).unwrap();
        for i in (0..3).filter(|&i| sink.wants(i)) {
            sink.write_at(i, 0, b"1").unwrap();
        }
        assert_eq!(sink.finish().unwrap().skipped.len(), 3);
        assert_eq!(listing(dir.path()), ["file", "folder"]);
        assert_eq!(fs::read(dir.path().join("file")).unwrap(), b"mine");
    }

    #[test]
    fn a_destination_that_is_a_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        fs::write(&out, "mine").unwrap();
        let entries = [file("a", 1)];
        let sink = prepare(&out, &entries, &[0], Existing::Overwrite, None, &());
        assert!(matches!(sink.err(), Some(Error::OutputExists(p)) if p == out));
    }

    #[test]
    fn downloaded_mark_is_passed_on() {
        let dir = tempfile::tempdir().unwrap();
        let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n".to_vec();
        let entries = [file("a.exe", 1), file("empty", 0)];
        for (name, mark) in [("marked", Some(mark)), ("plain", None)] {
            let out = dir.path().join(name);
            let sink = prepare(&out, &entries, &[0, 1], Existing::Stop, mark.clone(), &()).unwrap();
            sink.write_at(0, 0, b"1").unwrap();
            sink.finish().unwrap();
            assert_eq!(winfs::read_web_mark(&out.join("a.exe")), mark);
            assert_eq!(winfs::read_web_mark(&out.join("empty")), mark);
        }
    }

    #[test]
    fn the_top_folder_can_be_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let link = |target: &str| EntryKind::Link { target: target.into(), is_dir: false };
        let mut entries = [
            entry("Game", EntryKind::Dir),
            entry("GAME/data", EntryKind::Dir),
            file("Game/data/a", 1),
            file("game/b", 1),
            file("Game/aux", 1),
            entry("Game/beside", link("../secret")),
        ];
        entries[0].modified_ns = 1_500_000_000_000_000_000;
        let dates = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let before = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        for (name, there) in [("new", false), ("old", true)] {
            let out = dir.path().join(name);
            if there {
                fs::create_dir(&out).unwrap();
            }
            let sink =
                Sink::prepare(&out, &entries, &all(&entries), true, Existing::Stop, None, &());
            let sink = sink.unwrap();
            assert_eq!(dir.path().join("new.zipit-part").exists(), !there);
            sink.write_at(2, 0, b"1").unwrap();
            sink.write_at(3, 0, b"2").unwrap();
            let report = sink.finish().unwrap();
            let skipped: Vec<_> = report.skipped.iter().map(|item| item.path.clone()).collect();
            // Listed with their names in the archive.
            assert_eq!(skipped, ["Game/aux", "Game/beside"].map(PathBuf::from));
            assert_eq!(report.skipped[1].reason, "the link points outside the folder");
            assert_eq!(listing(&out), ["b", "data", r"data\a"]);
            // A folder that was there keeps its date.
            assert_eq!(dates(&out) == before, !there);
        }
    }

    #[test]
    fn links_are_created_last_and_only_inside() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let link = |path: &str, target: &str| {
            entry(path, EntryKind::Link { target: target.into(), is_dir: true })
        };
        let entries = [
            link("evil", r"C:\Windows"),
            link("up", ".."),
            link("real", "other"),
            file("real/x", 1),
        ];
        let sink = prepare(&out, &entries, &all(&entries), Existing::Stop, None, &()).unwrap();
        sink.write_at(3, 0, b"1").unwrap();
        let skipped = sink.finish().unwrap().skipped;
        assert_eq!(skipped.len(), 3);
        assert_eq!(listing(&out), ["real", r"real\x"]);
        assert!(!out.join("real").is_symlink());
    }

    #[test]
    fn a_good_link_works() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let entries = [
            entry("link", EntryKind::Link { target: "a.txt".into(), is_dir: false }),
            file("a.txt", 1),
        ];
        let sink = prepare(&out, &entries, &[0, 1], Existing::Stop, None, &()).unwrap();
        sink.write_at(1, 0, b"1").unwrap();
        let skipped = sink.finish().unwrap().skipped;
        if skipped.is_empty() {
            assert_eq!(fs::read(out.join("link")).unwrap(), b"1");
        } else {
            println!("Windows does not allow creating links here: {}", skipped[0].reason);
            assert_eq!(skipped[0].path, Path::new("link"));
        }
    }
}

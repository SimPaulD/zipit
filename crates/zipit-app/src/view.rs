//! What a screen shows for the files the user dropped, chose or opened.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Serialize, Serializer};
use zipit_core::checksum::Checksums;
use zipit_core::format::{Entry, EntryKind, looks_like_archive};
use zipit_core::names::{another_name, default_archive, default_folder, has_archive_name};
use zipit_core::other::is_part_of_archive;
use zipit_core::safe_path::fold_case;
use zipit_core::scan::{self, ItemKind, ScanItem};
use zipit_core::words::{count, size};
use zipit_core::{Archive, Error, Password, Progress, cant_change};

use crate::changes::{Mark, Unsaved};
use crate::looks::origin;
use crate::options::{Options, Type};
use crate::picks::{Picked, Picks};
use crate::words::{self, Message, explain};

pub enum Screen {
    Start,
    Pack(PackView),
    Open(ArchiveView),
    /// Even the names in it are secret.
    Locked(LockedView),
    Checksum(ChecksumView),
}

/// The names of the files, with why one can't be read if so.
pub struct ChecksumView {
    pub bytes: u64,
    pub files: Vec<(String, Result<Checksums, Message>)>,
}

pub struct PackView {
    pub title: String,
    pub files: u64,
    pub bytes: u64,
    /// How many items can't be packed.
    pub unreadable: u64,
    pub paths: Vec<PathBuf>,
    pub dest: PathBuf,
    pub options: Options,
}

pub struct ArchiveView {
    pub title: String,
    pub archive: Arc<Archive>,
    pub files: u64,
    pub bytes: u64,
    pub dest: PathBuf,
    /// Extract into the folder the archive is in, not into one of its own.
    pub here: bool,
    pub picks: Picks,
    pub unsaved: Unsaved,
    /// Why it can't be changed.
    pub fixed: Option<String>,
    /// The folder in it that is shown.
    pub folder: String,
    /// Different after everything that changes the list.
    pub list: u64,
    /// What just happened, for the line under the title.
    pub news: String,
}

#[derive(Clone)]
pub struct LockedView {
    pub title: String,
    pub path: PathBuf,
    pub here: bool,
}

/// One line in the list of an archive's contents.
#[derive(Debug, PartialEq, Serialize)]
pub struct Row {
    pub name: String,
    /// The full name in the archive.
    pub path: String,
    #[serde(rename = "size", serialize_with = "in_words")]
    pub bytes: u64,
    pub folder: bool,
    pub picked: Picked,
    pub state: State,
}

/// What will happen to a line when the changes are saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    #[default]
    Same,
    Deleted,
    Added,
    Renamed {
        was: String,
    },
}

fn in_words<S: Serializer>(bytes: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&size(*bytes))
}

/// The list is sent to the page in parts of this size.
pub const ROWS: usize = 500;

/// An archive on its own is opened, anything else is going to be packed. Reads only the
/// names and sizes of the files.
pub fn describe(paths: Vec<PathBuf>, progress: &dyn Progress) -> Result<Screen, Message> {
    match &*paths {
        [] => Ok(Screen::Start),
        [path] if is_archive(path) => open(path, false, progress),
        _ => to_pack(paths, Type::default(), progress),
    }
}

/// Opens an archive, whatever its name is. `here` is where to extract it to.
pub fn open(path: &Path, here: bool, progress: &dyn Progress) -> Result<Screen, Message> {
    let locked = LockedView { title: name(path), path: path.to_path_buf(), here };
    match locked.open(None, progress) {
        Ok(view) => Ok(Screen::Open(view)),
        Err(Error::PasswordNeeded) => Ok(Screen::Locked(locked)),
        Err(error) => Err(explain(&error)),
    }
}

/// Packs even a single archive.
pub fn to_pack(
    paths: Vec<PathBuf>,
    kind: Type,
    progress: &dyn Progress,
) -> Result<Screen, Message> {
    describe_pack(paths, kind, progress).map(Screen::Pack).map_err(|error| explain(&error))
}

/// The name of the item, or how many there are.
pub fn title(paths: &[PathBuf]) -> String {
    match paths {
        [path] => name(path),
        _ => count(paths.len() as u64, "item"),
    }
}

/// Something that is only named like one is opened too, to say what is wrong with it.
pub fn is_archive(path: &Path) -> bool {
    looks_like_archive(path)
        || (path.is_file() && (has_archive_name(path) || is_part_of_archive(path)))
}

impl LockedView {
    pub fn open(
        &self,
        password: Option<&Password>,
        progress: &dyn Progress,
    ) -> zipit_core::Result<ArchiveView> {
        let archive = Archive::open_with(&self.path, password, progress)?;
        let mut view = ArchiveView {
            title: self.title.clone(),
            files: files(&archive),
            bytes: archive.total_size(),
            dest: match self.path.parent() {
                Some(folder) if self.here => folder.to_path_buf(),
                // Nobody would find the folder of a file that is only looked at.
                _ => default_folder(&match origin(&self.path) {
                    Some(folder) => folder.join(self.path.file_name().unwrap_or_default()),
                    None => self.path.clone(),
                }),
            },
            here: self.here,
            picks: Picks::default(),
            unsaved: Unsaved::default(),
            fixed: None,
            folder: String::new(),
            list: 0,
            news: String::new(),
            archive: Arc::new(archive),
        };
        view.look();
        Ok(view)
    }
}

fn files(archive: &Archive) -> u64 {
    let is_file = |entry: &&Entry| matches!(entry.kind, EntryKind::File { .. });
    archive.entries().iter().filter(is_file).count() as u64
}

impl ArchiveView {
    /// Shows what was saved, in the same folder.
    pub fn saved(&mut self, archive: Archive) {
        self.files = files(&archive);
        self.bytes = archive.total_size();
        self.archive = Arc::new(archive);
        self.look();
        (self.picks, self.unsaved) = (Picks::default(), Unsaved::default());
        self.changed();
        self.news = "Saved. ".to_owned();
    }

    /// Extracting and deleting it ended early, and this is the archive now.
    pub fn stopped(&mut self, archive: Archive) {
        self.archive = Arc::new(archive);
        self.picks = Picks::default();
        self.look();
    }

    /// Finds out what can be done with the archive.
    fn look(&mut self) {
        match self.archive.rest() {
            Some(rest) => {
                // It can only go on where it was.
                (self.dest, self.here) = (rest.dest.clone(), false);
                self.fixed = Some(
                    "What is extracted already is gone from this archive. Continue to get the rest."
                        .to_owned(),
                );
            }
            None => self.fixed = cant_change(&self.archive).map(words::cant_change),
        }
    }

    /// How much of it is extracted, if it was stopped halfway.
    pub fn percent(&self) -> Option<u64> {
        let rest = self.archive.rest()?;
        Some((rest.done as f64 / rest.total.max(1) as f64 * 100.0) as u64)
    }

    /// After everything that changes the list.
    pub fn changed(&mut self) {
        self.folder = self.unsaved.nearest(self.archive.entries(), &self.folder);
        self.list += 1;
        self.news.clear();
    }

    pub fn rows(&self, from: usize) -> Vec<Row> {
        rows(self.archive.entries(), &self.unsaved, &self.picks, &self.folder, from)
    }
}

fn describe_pack(
    paths: Vec<PathBuf>,
    kind: Type,
    progress: &dyn Progress,
) -> zipit_core::Result<PackView> {
    let list = scan::list(&paths, &[], progress)?;
    let options = Options { kind, ..Options::default() };
    let dest = default_archive(&paths).unwrap_or_else(|| unnamed_archive(&paths));
    let is_file = |item: &&ScanItem| matches!(item.kind, ItemKind::File { .. });
    Ok(PackView {
        title: title(&paths),
        files: list.items.iter().filter(is_file).count() as u64,
        bytes: list.total_bytes,
        unreadable: list.skipped.len() as u64,
        dest: options.rename(&Options::default(), &dest, &paths),
        options,
        paths,
    })
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Where a drive, or an archive with other files, is packed to.
fn unnamed_archive(paths: &[PathBuf]) -> PathBuf {
    let first = paths.first().map_or(Path::new(""), |path| path);
    let dest = first.parent().unwrap_or(first).join("Archive.zipit");
    if dest.exists() { another_name(&dest) } else { dest }
}

/// What is directly in `folder`, starting with line `from`: folders first, then files.
pub fn rows(
    entries: &[Entry],
    unsaved: &Unsaved,
    picks: &Picks,
    folder: &str,
    from: usize,
) -> Vec<Row> {
    /// All in it, and whether some of it is picked and some isn't.
    #[derive(Default)]
    struct Inside {
        bytes: u64,
        /// What is deleted counts only if nothing else is left.
        deleted_bytes: u64,
        on: bool,
        off: bool,
        kept: bool,
        added: bool,
    }
    impl Inside {
        fn count(&mut self, mark: Mark, bytes: u64) {
            let sum = if mark == Mark::Deleted { &mut self.deleted_bytes } else { &mut self.bytes };
            *sum = sum.saturating_add(bytes);
            self.kept |= mark == Mark::Kept;
            self.added |= mark == Mark::Added;
        }

        fn mark(&self) -> Mark {
            match (self.kept, self.added) {
                (true, _) => Mark::Kept,
                (false, true) => Mark::Added,
                (false, false) => Mark::Deleted,
            }
        }
    }
    let mut folders: HashMap<String, Inside> = HashMap::new();
    let mut files = Vec::new();
    for line in unsaved.lines(entries) {
        let inside = match folder {
            "" => Some(&*line.path),
            _ => line.path.strip_prefix(folder).and_then(|rest| rest.strip_prefix('/')),
        };
        let Some(inside) = inside else { continue };
        let (name, is_inside) = match inside.split_once('/') {
            Some((name, _)) if !name.is_empty() => (name, true),
            _ if line.folder => (inside, false),
            _ => {
                files.push((inside.to_owned(), line.bytes, line.mark));
                continue;
            }
        };
        if !folders.contains_key(name) {
            folders.insert(name.to_owned(), Inside::default());
        }
        let Some(inside) = folders.get_mut(name) else { continue };
        inside.count(line.mark, line.bytes);
        if is_inside && line.mark != Mark::Deleted {
            let picked = !picks.is_empty() && picks.has(&line.path);
            inside.on |= picked;
            // A folder has no tick of its own if all its files were picked one by one.
            inside.off |= !picked && !line.folder;
        }
    }
    let mut folders: Vec<_> = folders.into_iter().collect();
    if unsaved.count() > 0 {
        // Something else has the name of what is deleted now. What was in the archive before,
        // spelled in another way, is another file.
        let old_names = unsaved.old_names();
        let is_new = |name: &str, mark: Mark| {
            let path = if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") };
            mark == Mark::Added || old_names.contains_key(&path)
        };
        let marks = folders.iter().map(|(name, inside)| (name, inside.mark()));
        let marks = marks.chain(files.iter().map(|(name, _, mark)| (name, *mark)));
        let mut taken: HashSet<String> = HashSet::new();
        let mut taken_in_any_case: HashSet<String> = HashSet::new();
        for (name, mark) in marks.filter(|(_, mark)| *mark != Mark::Deleted) {
            if is_new(name, mark) {
                taken_in_any_case.insert(fold_case(name));
            }
            taken.insert(name.clone());
        }
        let is_shown = |name: &str, mark: Mark| {
            mark != Mark::Deleted
                || !(taken.contains(name) || taken_in_any_case.contains(&fold_case(name)))
        };
        folders.retain(|(name, inside)| is_shown(name, inside.mark()));
        files.retain(|(name, _, mark)| is_shown(name, *mark));
    }
    let old_names = unsaved.old_names();
    let path = |name: &str| match folder {
        "" => name.to_owned(),
        _ => format!("{folder}/{name}"),
    };
    let was = |name: &str, mark| match mark {
        Mark::Added => None,
        _ if old_names.is_empty() => None,
        _ => old_names.get(&path(name)).copied(),
    };
    let row = |name: String, bytes, mark, is_folder, picked: Option<Picked>| Row {
        bytes,
        folder: is_folder,
        picked: picked.unwrap_or(match picks.has(&path(&name)) {
            true => Picked::All,
            false => Picked::None,
        }),
        path: path(&name),
        state: match (mark, was(&name, mark)) {
            (Mark::Kept, Some(was)) => State::Renamed { was: was.to_owned() },
            (Mark::Kept, None) => State::Same,
            (Mark::Deleted, _) => State::Deleted,
            (Mark::Added, _) => State::Added,
        },
        name,
    };
    // A line stays where it is when it gets another name.
    let place = |name: &str, mark| fold_case(was(name, mark).unwrap_or(name));
    folders.sort_by_cached_key(|(name, inside)| place(name, inside.mark()));
    files.sort_by_cached_key(|(name, _, mark)| place(name, *mark));
    let folders = folders.into_iter().map(|(name, inside)| {
        let picked = match (inside.on, inside.off) {
            (true, true) => Some(Picked::Some),
            (true, false) => Some(Picked::All),
            (false, true) => Some(Picked::None),
            (false, false) => None,
        };
        let mark = inside.mark();
        let bytes = if mark == Mark::Deleted { inside.deleted_bytes } else { inside.bytes };
        row(name, bytes, mark, true, picked)
    });
    let files = files.into_iter().map(|(name, bytes, mark)| row(name, bytes, mark, false, None));
    folders.chain(files).skip(from).take(ROWS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    use zipit_core::{Mode, PackOptions, pack};

    fn archive(dir: &Path, name: &str) -> PathBuf {
        let (folder, out) = (dir.join("MyGame"), dir.join(name));
        fs::create_dir_all(folder.join("data")).unwrap();
        fs::write(folder.join("data/level.dat"), [7; 3000]).unwrap();
        fs::write(folder.join("readme.txt"), "hi").unwrap();
        pack(&[folder], &out, &PackOptions::new(Mode::Fast), &()).unwrap();
        out
    }

    fn pack_view(paths: &[&Path]) -> PackView {
        match describe(paths.iter().map(|path| path.to_path_buf()).collect(), &()) {
            Ok(Screen::Pack(view)) => view,
            Ok(Screen::Open(view)) => panic!("opened {}", view.title),
            Ok(Screen::Locked(view)) => panic!("{} is locked", view.title),
            Ok(Screen::Start | Screen::Checksum(_)) => panic!("another screen"),
            Err(message) => panic!("{message:?}"),
        }
    }

    fn problem(path: &Path) -> Message {
        describe(vec![path.to_path_buf()], &()).err().expect("no problem was reported")
    }

    #[test]
    fn nothing_leads_to_the_start_screen() {
        assert!(matches!(describe(vec![], &()), Ok(Screen::Start)));
    }

    #[test]
    fn an_archive_is_opened_whatever_its_name_is() {
        let dir = tempfile::tempdir().unwrap();
        for (name, folder) in [("MyGame.zipit", "MyGame"), ("renamed.bak", "renamed")] {
            let path = archive(dir.path(), name);
            let Ok(Screen::Open(view)) = describe(vec![path], &()) else { panic!("{name}") };
            assert_eq!((view.files, view.bytes), (2, 3002));
            assert_eq!(view.title, name);
            assert_eq!(view.dest, dir.path().join(folder));
            assert_eq!(view.archive.entries().len(), 3);
        }
    }

    #[test]
    fn a_folder_is_packed() {
        let dir = tempfile::tempdir().unwrap();
        archive(dir.path(), "other.zipit");
        let view = pack_view(&[&dir.path().join("MyGame")]);
        assert_eq!((&*view.title, view.files, view.bytes, view.unreadable), ("MyGame", 2, 3002, 0));
        assert_eq!(view.paths, [dir.path().join("MyGame")]);
        assert_eq!(view.dest, dir.path().join("MyGame.zipit"));
    }

    #[test]
    fn an_archive_among_other_files_is_packed_with_them() {
        let dir = tempfile::tempdir().unwrap();
        let (path, readme) = (archive(dir.path(), "a.zipit"), dir.path().join("MyGame/readme.txt"));
        let view = pack_view(&[&path, &readme]);
        assert_eq!((&*view.title, view.files), ("2 items", 2));
        // Named after the first item, it would replace that item.
        assert_eq!(view.dest, dir.path().join("Archive.zipit"));
        let archive_first = dir.path().join("Archive.zipit");
        fs::rename(path, &archive_first).unwrap();
        let view = pack_view(&[&archive_first, &readme]);
        assert_eq!(view.dest, dir.path().join("Archive (2).zipit"));
    }

    #[test]
    fn items_that_cant_be_packed_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, outside) = (dir.path().join("folder"), dir.path().join("outside"));
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&outside).unwrap();
        zipit_testkit::junction(&folder.join("jump"), &outside);
        assert_eq!(pack_view(&[&folder]).unreadable, 1);
    }

    #[test]
    fn a_damaged_archive_is_called_that() {
        let dir = tempfile::tempdir().unwrap();
        let path = archive(dir.path(), "a.zipit");
        let data = fs::read(&path).unwrap();
        fs::write(&path, &data[..data.len() - 20]).unwrap();
        assert_eq!(problem(&path).title, "This archive is damaged");
        fs::write(&path, "").unwrap();
        assert_eq!(problem(&path).title, "This isn't an archive zipit can open");
    }

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../zipit-core/tests/fixtures").join(name)
    }

    #[test]
    fn archives_of_other_programs_are_opened_if_they_are_called_that() {
        let dir = tempfile::tempdir().unwrap();
        for (from, name) in [
            ("zip/nanazip-deflate.zip", "a.zip"),
            // The content counts.
            ("rar/rar5_win32.rar", "b.zip"),
            ("tar/windows.tar.gz", "c.tgz"),
            ("7z/nanazip-lzma2.7z", "d.7z"),
        ] {
            let path = dir.path().join(name);
            fs::copy(sample(from), &path).unwrap();
            let Ok(Screen::Open(view)) = describe(vec![path], &()) else { panic!("{name}") };
            assert!(view.files >= 5, "{name}");
        }
        for name in ["report.docx", "game.jar", "photo.jpg"] {
            let path = dir.path().join(name);
            fs::copy(sample("zip/nanazip-deflate.zip"), &path).unwrap();
            assert_eq!(pack_view(&[&path]).title, name);
        }
        let path = dir.path().join("broken.zip");
        fs::write(&path, &fs::read(sample("zip/nanazip-deflate.zip")).unwrap()[..3000]).unwrap();
        assert_eq!(problem(&path).title, "This archive is damaged");
        fs::write(&path, "no archive at all").unwrap();
        assert_eq!(problem(&path).title, "This isn't an archive zipit can open");
    }

    /// The names are only known after reading all of it.
    #[test]
    fn reading_a_large_compressed_archive_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("large"), vec![0; 300 << 20]).unwrap();
        let tar = std::process::Command::new(r"C:\Windows\System32\tar.exe")
            .args(["-czf", "a.tgz", "large"])
            .current_dir(dir.path())
            .status();
        assert!(tar.unwrap().success());
        let path = vec![dir.path().join("a.tgz")];
        let start = Instant::now();
        assert!(describe(path.clone(), &()).is_ok());
        let needed = start.elapsed();
        let start = Instant::now();
        assert_eq!(describe(path, &Cancelled).err().unwrap().title, "Cancelled");
        assert!(start.elapsed() < needed / 5, "{:?} of {needed:?}", start.elapsed());
    }

    /// `.2024` could be a part of something, but usually it's a year.
    #[test]
    fn a_number_at_the_end_does_not_make_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["invoices.2024", "notes.001", "report.v2.123"] {
            let path = dir.path().join(name);
            fs::write(&path, "hello").unwrap();
            assert_eq!(pack_view(&[&path]).title, name);
        }
        // With an archive as the first part, it is one.
        for part in 1..=3 {
            let from = sample(&format!("7z/nanazip-parts.7z.00{part}"));
            fs::copy(from, dir.path().join(format!("x.00{part}"))).unwrap();
        }
        let third = dir.path().join("x.003");
        assert!(matches!(describe(vec![third.clone()], &()), Ok(Screen::Open(_))));
        fs::remove_file(dir.path().join("x.002")).unwrap();
        assert!(problem(&third).detail.contains("x.002"));
    }

    #[test]
    fn a_missing_file_is_reported_with_its_name() {
        let message = problem(Path::new(r"C:\does not exist\a.txt"));
        assert_eq!(message.title, "Something wasn't found");
        assert!(message.detail.starts_with(r"C:\does not exist\a.txt"), "{}", message.detail);
    }

    fn entry(path: &str, size: Option<u64>) -> Entry {
        let kind = match size {
            Some(size) => EntryKind::File { size, runs: vec![] },
            None => EntryKind::Dir,
        };
        Entry { path: path.into(), kind, modified_ns: 0, readonly: false, hidden: false }
    }

    fn row(name: &str, path: &str, bytes: u64, folder: bool) -> Row {
        let (picked, state) = (Picked::None, State::Same);
        Row { name: name.into(), path: path.into(), bytes, folder, picked, state }
    }

    #[test]
    fn folders_come_first_and_show_their_total_size() {
        let entries = [
            entry("b.txt", Some(5)),
            entry("Zebra", None),
            entry("Zebra/deep/x", Some(10)),
            entry("Zebra/y", Some(1)),
            entry("A.txt", Some(2)),
            // Folders need not be listed themselves.
            entry("audio/song", Some(7)),
        ];
        assert_eq!(
            rows(&entries, &Unsaved::default(), &Picks::default(), "", 0),
            [
                row("audio", "audio", 7, true),
                row("Zebra", "Zebra", 11, true),
                row("A.txt", "A.txt", 2, false),
                row("b.txt", "b.txt", 5, false),
            ]
        );
        assert_eq!(
            rows(&entries, &Unsaved::default(), &Picks::default(), "Zebra", 0),
            [row("deep", "Zebra/deep", 10, true), row("y", "Zebra/y", 1, false)]
        );
        assert_eq!(rows(&entries, &Unsaved::default(), &Picks::default(), "Zeb", 0), []);
    }

    #[test]
    fn a_deleted_file_stays_visible_beside_one_in_another_case() {
        let entries = [entry("README", Some(1)), entry("readme", Some(2)), entry("x", Some(3))];
        let (none, mut unsaved) = (Picks::default(), Unsaved::default());
        unsaved.delete(&entries, &none, Some("readme")).unwrap();
        let states = |unsaved: &Unsaved| {
            let rows = rows(&entries, unsaved, &none, "", 0).into_iter();
            rows.map(|row| (row.name, row.state)).collect::<Vec<_>>()
        };
        let line = |name: &str, state| (name.to_owned(), state);
        let mut rows = states(&unsaved);
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let want =
            [line("README", State::Same), line("readme", State::Deleted), line("x", State::Same)];
        assert_eq!(rows, want);
    }

    #[test]
    fn changes_are_seen_in_the_list() {
        let entries = [
            entry("Beach/1", Some(10)),
            entry("Mountains", None),
            entry("Mountains/1", Some(3)),
            entry("Mountains/2", Some(4)),
            entry("map.pdf", Some(5)),
            entry("old", Some(6)),
        ];
        let (none, mut unsaved) = (Picks::default(), Unsaved::default());
        unsaved.rename(&entries, "Mountains", "Alps").unwrap();
        unsaved.delete(&entries, &none, Some("Alps/1")).unwrap();
        unsaved.delete(&entries, &none, Some("map.pdf")).unwrap();
        let states = |unsaved: &Unsaved, folder| {
            let rows = rows(&entries, unsaved, &none, folder, 0).into_iter();
            rows.map(|row| (row.name, row.bytes, row.state)).collect::<Vec<_>>()
        };
        let line = |name: &str, bytes, state| (name.to_owned(), bytes, state);
        // Not in the order of the new names, or lines would jump away.
        assert_eq!(
            states(&unsaved, ""),
            [
                line("Beach", 10, State::Same),
                line("Alps", 4, State::Renamed { was: "Mountains".into() }),
                line("map.pdf", 5, State::Deleted),
                line("old", 6, State::Same),
            ]
        );
        assert_eq!(
            states(&unsaved, "Alps"),
            [line("1", 3, State::Deleted), line("2", 4, State::Same)]
        );
        // What takes the place of something deleted hides it, and every name is there once.
        unsaved.rename(&entries, "old", "MAP.pdf").unwrap();
        assert_eq!(
            states(&unsaved, "")[2..],
            [line("MAP.pdf", 6, State::Renamed { was: "old".into() })]
        );
        // It doesn't jump away when it is deleted, either.
        unsaved.delete(&entries, &none, Some("Alps")).unwrap();
        assert_eq!(states(&unsaved, "")[1], line("Alps", 7, State::Deleted));
        assert!(states(&unsaved, "Alps").iter().all(|line| line.2 == State::Deleted));
    }

    #[test]
    fn long_lists_come_in_parts() {
        let entries: Vec<_> = (0..1200).map(|i| entry(&format!("{i:04}"), Some(i))).collect();
        assert_eq!(rows(&entries, &Unsaved::default(), &Picks::default(), "", 0).len(), 500);
        let last = rows(&entries, &Unsaved::default(), &Picks::default(), "", 1000);
        assert_eq!((last.len(), &*last[0].name), (200, "1000"));
        assert_eq!(rows(&entries, &Unsaved::default(), &Picks::default(), "", 1200), []);
    }

    #[test]
    fn odd_names_from_a_hostile_archive_do_no_harm() {
        let entries = [entry("", Some(1)), entry("/x", Some(2)), entry("a//b", Some(u64::MAX))];
        let all = rows(&entries, &Unsaved::default(), &Picks::default(), "", 0);
        assert_eq!(
            all,
            [row("a", "a", u64::MAX, true), row("", "", 1, false), row("/x", "/x", 2, false)]
        );
        assert_eq!(
            rows(&entries, &Unsaved::default(), &Picks::default(), "a", 0),
            [row("/b", "a//b", u64::MAX, false)]
        );
    }

    struct Cancelled;
    impl Progress for Cancelled {
        fn cancelled(&self) -> bool {
            true
        }
    }

    #[test]
    fn reading_a_large_folder_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            fs::write(dir.path().join(i.to_string()), "").unwrap();
        }
        let start = Instant::now();
        let message = describe(vec![dir.path().to_path_buf()], &Cancelled).err().unwrap();
        assert_eq!(message.title, "Cancelled");
        assert!(start.elapsed() < Duration::from_millis(100), "{:?}", start.elapsed());
    }
}

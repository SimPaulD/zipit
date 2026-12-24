//! Adding, deleting and renaming in an archive that is there already.
//!
//! The old archive is never touched. A complete new one is written beside it, which gets
//! what stays without compressing it again where the type allows that. Only when it is
//! checked does it take the place of the old one.

mod seven;
mod tar;
mod zip;
mod zipit;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::extract::Only;
use crate::format::{Entry, EntryKind};
use crate::other::guarded;
use crate::pack::{check, filled};
use crate::safe_path::{NameSet, fold_case, safe_join};
use crate::scan::{ItemKind, Scan, ScanItem, scan_into};
use crate::write::split::{Output, left};
use crate::write::{Target, Written};
use crate::{
    Archive, Error, Kind, Originals, PackKind, PackOptions, PackReport, Progress, Result, winfs,
};

/// What should be different. Paths are the ones in the archive, with `/`. A folder stands for
/// everything in it.
///
/// Deleting comes first, then renaming in this order, then adding.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub delete: Vec<String>,
    /// The whole old path and the whole new one.
    pub rename: Vec<(String, String)>,
    /// What to add, and the folder in the archive it goes into; "" is the top.
    pub add: Vec<(PathBuf, String)>,
    /// Exactly these items, under exactly these names. A folder comes without what is in it.
    pub add_as: Vec<ScanItem>,
    /// Added files replace those with the same name. Otherwise that is
    /// [`Error::WouldOverwrite`], with paths in the archive.
    pub replace: bool,
}

/// Why an archive has to stay as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CantChange {
    Rar,
    SingleFile,
    Split,
    Program,
    ReadOnlyType,
    HoldsUnknown,
}

impl fmt::Display for CantChange {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Rar => "zipit can't change .rar files, because only WinRAR may create them",
            Self::SingleFile => "this file isn't an archive, but a single compressed file",
            Self::Split => "this archive has several parts, and zipit can't change those",
            Self::Program => "zipit can't change self-extracting archives",
            Self::ReadOnlyType => "zipit can open this type, but not change it",
            Self::HoldsUnknown => {
                "this archive is damaged or holds something zipit can't read, which would be lost"
            }
        })
    }
}

/// What stays of an archive, and what is new.
pub(crate) struct Plan {
    /// In the order of the entries.
    pub keep: Vec<Kept>,
    pub add: Scan,
}

pub(crate) struct Kept {
    /// Its number in [`Archive::entries`].
    pub entry: usize,
    pub path: String,
}

/// Why this archive can't be changed, or `None`.
pub fn cant_change(archive: &Archive) -> Option<CantChange> {
    let is_tar = || archive.reader::<crate::other::tar::TarReader>().is_some();
    match archive.kind() {
        Kind::Rar => Some(CantChange::Rar),
        _ if archive.origin().is_split => Some(CantChange::Split),
        _ if archive.origin().is_program => Some(CantChange::Program),
        Kind::Gz | Kind::Bz2 | Kind::Xz | Kind::Zst if !is_tar() => Some(CantChange::SingleFile),
        Kind::Lz4 | Kind::Br | Kind::Lz | Kind::Z | Kind::Lzma if !is_tar() => {
            Some(CantChange::SingleFile)
        }
        _ if type_of(archive.kind()).is_none() => Some(CantChange::ReadOnlyType),
        _ if !archive.left_out().is_empty() => Some(CantChange::HoldsUnknown),
        _ => None,
    }
}

/// The type that the new archive gets.
fn type_of(kind: Kind) -> Option<PackKind> {
    Some(match kind {
        Kind::Zipit => PackKind::Zipit,
        Kind::Zip => PackKind::Zip,
        Kind::SevenZip => PackKind::SevenZip,
        Kind::Tar => PackKind::Tar,
        Kind::Gz => PackKind::TarGz,
        Kind::Bz2 => PackKind::TarBz2,
        Kind::Xz => PackKind::TarXz,
        Kind::Zst => PackKind::TarZst,
        _ => return None,
    })
}

/// Replaces the archive by one with these changes, which has the same type and password.
/// Only the mode, the threads and the memory of `opts` matter.
///
/// If anything goes wrong, the archive is still what it was. That is also so if a file that
/// should be added can't be read.
pub fn change(
    archive: &Archive,
    changes: &Changes,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<PackReport> {
    change_with(archive, changes, opts, progress, &rewrite)
}

fn rewrite(
    old: &Archive,
    plan: Plan,
    out: &mut dyn Target,
    opts: &PackOptions,
    progress: &dyn Progress,
) -> Result<Written> {
    match opts.kind {
        PackKind::Zipit => zipit::rewrite(old, plan, out, opts, progress),
        PackKind::Zip => zip::rewrite(old, plan, out, opts, progress),
        PackKind::SevenZip => seven::rewrite(old, plan, out, opts, progress),
        _ => tar::rewrite(old, plan, out, opts, progress),
    }
}

type RewriteFn<'a> =
    &'a dyn Fn(&Archive, Plan, &mut dyn Target, &PackOptions, &dyn Progress) -> Result<Written>;

fn change_with(
    archive: &Archive,
    changes: &Changes,
    opts: &PackOptions,
    progress: &dyn Progress,
    rewrite: RewriteFn,
) -> Result<PackReport> {
    if let Some(why) = cant_change(archive) {
        return Err(Error::CantChange(why));
    }
    let kind = type_of(archive.kind()).ok_or(Error::CantChange(CantChange::ReadOnlyType))?;
    if archive.locked() {
        return Err(Error::PasswordNeeded);
    }
    same_as_opened(archive)?;
    let io_error = |source| Error::Io { path: archive.path().to_path_buf(), source };
    // A link should lead to the new archive, not be replaced by it.
    let mut path = std::path::absolute(archive.path()).map_err(io_error)?;
    let meta = path.symlink_metadata().map_err(io_error)?;
    if meta.is_symlink() {
        path = std::fs::canonicalize(&path).map_err(io_error)?;
    }
    if path.metadata().map_err(io_error)?.permissions().readonly() {
        let reason = io::Error::new(io::ErrorKind::PermissionDenied, "the archive is read-only");
        return Err(io_error(reason));
    }
    let opts = &PackOptions {
        kind,
        password: archive.password(),
        overwrite: true,
        split: None,
        recycle: false,
        exe: None,
        ..opts.clone()
    };

    let exclude = [&[path.clone()][..], &left(&path)].concat();
    let scan = scan_into(&changes.add, &changes.add_as, &exclude, progress)?;
    let is_input = |path: &&PathBuf| changes.add.iter().any(|(input, _)| input == *path);
    if let Some(path) = scan.excluded.iter().find(is_input) {
        return Err(Error::OutputIsInput(path.clone()));
    }
    unreadable(scan.unreadable, &scan.skipped)?;
    let plan = plan(archive.entries(), changes, scan)?;
    let size = |kept: &Kept| archive.entries().get(kept.entry).and_then(Entry::file_size);
    let kept: u64 = plan.keep.iter().filter_map(size).fold(0, u64::saturating_add);
    let total = kept.saturating_add(plan.add.total_bytes);

    let is_file = |item: &&ScanItem| matches!(item.kind, ItemKind::File { .. });
    let added = plan.add.items.iter().filter(is_file).count() as u64;
    let file = Output::create(&path, None)?;
    let (finished, written) =
        filled(file, &path, |file| guarded(|| rewrite(archive, plan, file, opts, progress)))?;
    unreadable(written.unreadable, &written.skipped)?;
    let folder = path.parent().unwrap_or(&path);
    check(finished.path(), opts, &written, progress).map_err(|e| e.or_gone(folder, &path))?;
    if let Some(mark) = archive.web_mark() {
        // Some drives have no place for it. Then the old archive had none either.
        winfs::write_web_mark(finished.path(), mark).map_err(io_error)?;
    }
    same_as_opened(archive)?;
    let packed_bytes = finished.len;
    finished.take_place_of(&path).map_err(|e| e.or_gone(folder, &path))?;
    progress.update(total, total, packed_bytes);
    Ok(PackReport {
        path: archive.path().to_path_buf(),
        beside: None,
        parts: 1,
        files: written.files,
        added,
        raw_bytes: written.raw_bytes,
        packed_bytes,
        skipped: written.skipped,
        originals: Originals::Kept,
        kept_old: false,
    })
}

/// Whether these changes fit together and to what is in an archive. Looks at nothing on the
/// disk, and so not at [`Changes::add`].
pub fn check_changes(entries: &[Entry], changes: &Changes) -> Result<()> {
    let scan = Scan { items: changes.add_as.clone(), ..Scan::default() };
    plan(entries, changes, scan).map(drop)
}

/// Fails if another program has written to the archive or replaced it.
fn same_as_opened(archive: &Archive) -> Result<()> {
    let now = std::fs::File::open(archive.path()).and_then(|file| winfs::FileId::of(&file));
    let same = now.is_ok_and(|now| archive.origin().id == Some(now));
    if same { Ok(()) } else { Err(Error::ChangedMeanwhile(archive.path().to_path_buf())) }
}

/// Nobody wants to save changes and find out later that something is missing.
fn unreadable(is_unreadable: bool, skipped: &[crate::Skipped]) -> Result<()> {
    match skipped.last() {
        Some(last) if is_unreadable => {
            let source = io::Error::other(last.reason.clone());
            Err(Error::Io { path: last.path.clone(), source })
        }
        _ => Ok(()),
    }
}

/// An entry that stays, with its name in the form that Windows compares.
struct Item<'a> {
    kept: Kept,
    folded: String,
    entry: &'a Entry,
}

impl Item<'_> {
    fn is_dir(&self) -> bool {
        self.entry.kind == EntryKind::Dir
    }
}

fn plan(entries: &[Entry], changes: &Changes, scan: Scan) -> Result<Plan> {
    let deleted = match &changes.delete[..] {
        [] => Vec::new(),
        names => Only::new(names, entries).find(entries)?,
    };
    let deleted: HashSet<usize> = deleted.into_iter().collect();
    let gone: HashSet<&str> =
        deleted.iter().filter_map(|&entry| Some(&*entries.get(entry)?.path)).collect();
    let left = entries.iter().enumerate().filter(|(entry, _)| !deleted.contains(entry));
    let mut items: Vec<_> = left
        .map(|(number, entry)| Item {
            kept: Kept { entry: number, path: entry.path.clone() },
            folded: fold_case(&entry.path),
            entry,
        })
        .collect();
    for (from, to) in &changes.rename {
        rename(&mut items, from, to)?;
    }
    let add = place_added(&mut items, &gone, changes, scan)?;
    Ok(Plan { keep: items.into_iter().map(|item| item.kept).collect(), add })
}

/// Whether this path is that folder, or something in it.
fn is_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn check_name(name: &str) -> Result<()> {
    safe_join(Path::new(""), name).map(drop).map_err(|_| Error::BadName(name.to_owned()))
}

fn rename(items: &mut [Item], from: &str, to: &str) -> Result<()> {
    check_name(to)?;
    let (old, new) = (fold_case(from), fold_case(to));
    if old != new && is_in(&new, &old) {
        return Err(Error::BadName(to.to_owned()));
    }
    // On Linux, only the same name in the same case is this one.
    let is_exact = items.iter().any(|item| is_in(&item.kept.path, from));
    let is_meant = |item: &Item| match is_exact {
        true => is_in(&item.kept.path, from),
        false => is_in(&item.folded, &old),
    };
    let mut found = false;
    for item in &*items {
        if is_meant(item) {
            found = true;
        } else if is_in(&item.folded, &new) || (!item.is_dir() && is_in(&new, &item.folded)) {
            // It is taken, or it would be inside a file.
            return Err(Error::BadName(to.to_owned()));
        }
    }
    if !found {
        return Err(Error::NoSuchEntry(from.to_owned()));
    }
    let levels = from.split('/').count();
    // Two of them could get the same name now.
    let mut names: HashMap<String, String> = HashMap::new();
    for item in items.iter_mut().filter(|item| is_meant(item)) {
        let inside = item.kept.path.split('/').skip(levels);
        let path = [to].into_iter().chain(inside).collect::<Vec<_>>().join("/");
        check_name(&path)?;
        let before = names.insert(path.clone(), item.kept.path.clone());
        if before.is_some_and(|before| before != item.kept.path) {
            return Err(Error::BadName(to.to_owned()));
        }
        (item.folded, item.kept.path) = (fold_case(&path), path);
    }
    Ok(())
}

/// Finds the place of everything that is added, and takes away what it replaces. What takes
/// the place of something in `gone`, which was deleted, needs no other.
fn place_added(
    items: &mut Vec<Item>,
    gone: &HashSet<&str>,
    changes: &Changes,
    mut scan: Scan,
) -> Result<Scan> {
    for (_, folder) in changes.add.iter().filter(|(_, folder)| !folder.is_empty()) {
        check_name(folder)?;
    }
    if scan.items.is_empty() {
        return Ok(scan);
    }
    let mut names = NameSet::new();
    for item in &changes.add_as {
        check_name(&item.stored)?;
        if !names.insert(&item.stored) {
            return Err(Error::BadName(item.stored.clone()));
        }
    }
    // How the archive spells each of its folders. Not all have an entry of their own.
    let mut folders: HashMap<String, String> = HashMap::new();
    let mut spelled: HashSet<&str> = HashSet::new();
    let mut files: HashMap<&str, Vec<&str>> = HashMap::new();
    for item in &*items {
        let path = &*item.kept.path;
        let mut ends: Vec<_> = path.match_indices('/').map(|(end, _)| end).collect();
        if item.is_dir() {
            ends.push(path.len());
        } else {
            files.entry(&item.folded).or_default().push(path);
        }
        for end in ends.into_iter().rev() {
            let folder = &path[..end];
            if !spelled.insert(folder) {
                break;
            }
            folders.entry(fold_case(folder)).or_insert_with(|| folder.to_owned());
        }
    }
    // What goes, and the name to ask about.
    let mut replaced: Vec<(String, String)> = Vec::new();
    let mut added = Vec::with_capacity(scan.items.len());
    for mut item in std::mem::take(&mut scan.items) {
        let (above, name) = item.stored.rsplit_once('/').unwrap_or(("", &item.stored));
        let mut path = String::new();
        for part in above.split('/').filter(|part| !part.is_empty()) {
            path = join(&path, part);
            let folded = fold_case(&path);
            if files.contains_key(&*folded) {
                return Err(Error::BadName(path));
            }
            if !spelled.contains(&*path) {
                path = folders.entry(folded).or_insert(path).clone();
            }
        }
        let path = join(&path, name);
        let folded = fold_case(&path);
        if item.kind == ItemKind::Dir {
            if files.contains_key(&*folded) {
                return Err(Error::BadName(path));
            }
            if folders.contains_key(&folded) {
                continue;
            }
            folders.insert(folded, path.clone());
        } else if folders.contains_key(&folded) {
            return Err(Error::BadName(path));
        } else if let Some(there) = files.get(&*folded).filter(|_| !gone.contains(&*path)) {
            match &there[..] {
                there if there.contains(&&*path) => replaced.push((path.clone(), path.clone())),
                [one] => replaced.push(((*one).to_owned(), path.clone())),
                all => replaced.extend(all.iter().map(|&old| (old.to_owned(), old.to_owned()))),
            }
        }
        item.stored = path;
        added.push(item);
    }
    if !replaced.is_empty() && !changes.replace {
        return Err(Error::WouldOverwrite(replaced.into_iter().map(|(_, p)| p.into()).collect()));
    }
    let replaced: HashSet<_> = replaced.into_iter().map(|(old, _)| old).collect();
    items.retain(|item| item.is_dir() || !replaced.contains(&item.kept.path));
    scan.items = added;
    Ok(scan)
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

/// For work that begins when a part of the whole is done.
struct Shifted<'a> {
    before: u64,
    total: u64,
    progress: &'a dyn Progress,
}

impl Progress for Shifted<'_> {
    fn update(&self, done: u64, _: u64, packed: u64) {
        self.progress.update(self.before.saturating_add(done), self.total, packed);
    }

    fn working(&self, done: u64, _: u64) {
        self.progress.working(self.before.saturating_add(done), self.total);
    }

    fn cancelled(&self) -> bool {
        self.progress.cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::FileKind;
    use std::fs;

    fn entry(path: &str) -> Entry {
        let kind = match path.ends_with('/') {
            true => EntryKind::Dir,
            false => EntryKind::File { size: 1, runs: Vec::new() },
        };
        let path = path.trim_end_matches('/').to_owned();
        Entry { path, kind, modified_ns: 0, readonly: false, hidden: false }
    }

    fn item(path: &str) -> ScanItem {
        let kind = match path.ends_with('/') {
            true => ItemKind::Dir,
            false => ItemKind::File { size: 1, kind: FileKind::Text },
        };
        let stored = path.trim_end_matches('/').to_owned();
        let source = PathBuf::new();
        ScanItem { source, stored, kind, modified_ns: 0, readonly: false, hidden: false }
    }

    /// The paths that stay, then `+`, then those that are added.
    fn planned(old: &[&str], changes: &Changes, add: &[&str]) -> Result<String> {
        let entries: Vec<_> = old.iter().map(|path| entry(path)).collect();
        let items = add.iter().map(|path| item(path)).collect();
        let plan = plan(&entries, changes, Scan { items, ..Default::default() })?;
        let keep = plan.keep.iter().map(|kept| &*kept.path);
        let add = plan.add.items.iter().map(|item| &*item.stored);
        Ok(keep.chain(["+"]).chain(add).collect::<Vec<_>>().join(" "))
    }

    const OLD: [&str; 6] = ["a/", "a/b/", "a/b/1.txt", "a/2.txt", "ab.txt", "no/entry/3.txt"];

    fn changes(delete: &[&str], rename: &[(&str, &str)]) -> Changes {
        let delete = delete.iter().map(|name| name.to_string()).collect();
        let rename = rename.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        Changes { delete, rename, ..Default::default() }
    }

    #[test]
    fn a_folder_stands_for_everything_in_it() {
        for (delete, rename, want) in [
            (&["a"][..], &[][..], "ab.txt no/entry/3.txt +"),
            (&["A/B", "no"], &[], "a a/2.txt ab.txt +"),
            (&[], &[("a", "x/y")], "x/y x/y/b x/y/b/1.txt x/y/2.txt ab.txt no/entry/3.txt +"),
            (&[], &[("a/b", "b")], "a b b/1.txt a/2.txt ab.txt no/entry/3.txt +"),
            (&[], &[("NO/entry", "no/ẞ")], "a a/b a/b/1.txt a/2.txt ab.txt no/ẞ/3.txt +"),
            // One after the other, and after deleting.
            (&["ab.txt", "no"], &[("a/2.txt", "ab.txt"), ("a", "2")], "2 2/b 2/b/1.txt ab.txt +"),
        ] {
            assert_eq!(planned(&OLD, &changes(delete, rename), &[]).unwrap(), want);
        }
    }

    /// What the window asks after every change, long before anything is written.
    #[test]
    fn impossible_changes_are_known_before() {
        let entries: Vec<_> = OLD.iter().map(|path| entry(path)).collect();
        let check = |mut changes: Changes, add: &[&str]| {
            changes.add_as = add.iter().map(|path| item(path)).collect();
            check_changes(&entries, &changes)
        };
        let taken = |rename: &[(&str, &str)], add: &[&str]| check(changes(&[], rename), add);
        assert!(check(changes(&["ab.txt"], &[("a/2.txt", "ab.txt")]), &["a/2.txt", "n/"]).is_ok());
        for (rename, add) in [
            (&[("a/2.txt", "ab.txt")][..], &[][..]),
            (&[], &["a"]),
            (&[], &["nul.txt"]),
            (&[], &["x", "X"]),
        ] {
            assert!(matches!(taken(rename, add), Err(Error::BadName(_))), "{rename:?} {add:?}");
        }
        assert!(matches!(taken(&[], &["AB.txt"]), Err(Error::WouldOverwrite(_))));
    }

    #[test]
    fn upper_and_lower_case_can_be_changed() {
        let got = planned(&["a/", "a/x"], &changes(&[], &[("a", "A"), ("A/x", "A/X")]), &[]);
        assert_eq!(got.unwrap(), "A A/X +");
    }

    /// On Linux, these are different files and folders.
    #[test]
    fn a_name_in_another_case_is_another_file() {
        let old = ["README", "readme", "Docs/", "Docs/1", "docs/", "docs/1", "docs/2"];
        let replace = |delete: &[&str]| Changes { replace: true, ..changes(delete, &[]) };
        let all = "README readme Docs Docs/1 docs docs/1 docs/2";
        for (changes, add, want) in [
            (changes(&["readme"], &[]), &[][..], "README Docs Docs/1 docs docs/1 docs/2 +"),
            (changes(&["docs"], &[]), &[], "README readme Docs Docs/1 +"),
            (changes(&["Docs/2"], &[]), &[], "README readme Docs Docs/1 docs docs/1 +"),
            (
                changes(&[], &[("README", "notes"), ("docs", "x")]),
                &[],
                "notes readme Docs Docs/1 x x/1 x/2 +",
            ),
            (replace(&[]), &["readme"], "README Docs Docs/1 docs docs/1 docs/2 + readme"),
            (
                replace(&[]),
                &["docs/1", "Docs/3"],
                "README readme Docs Docs/1 docs docs/2 + docs/1 Docs/3",
            ),
            (
                changes(&["readme"], &[]),
                &["readme"],
                "README Docs Docs/1 docs docs/1 docs/2 + readme",
            ),
            (Changes::default(), &["docs/", "docs/4"], &format!("{all} + docs/4")),
        ] {
            assert_eq!(planned(&old, &changes, add).unwrap(), want);
        }
        // No two get the same name, and whoever is asked hears about everything that goes.
        for (from, to) in [("ReadMe", "notes"), ("README", "readme"), ("DOCS", "x")] {
            let result = planned(&old, &changes(&[], &[(from, to)]), &[]);
            assert!(matches!(&result, Err(Error::BadName(name)) if name == to), "{result:?}");
        }
        let result = planned(&old, &Changes::default(), &["ReadMe"]);
        let want = ["README", "readme"].map(PathBuf::from);
        assert!(
            matches!(&result, Err(Error::WouldOverwrite(files)) if *files == want),
            "{result:?}"
        );
    }

    #[test]
    fn bad_new_names_are_refused() {
        for (from, to) in [
            ("ab.txt", "a/2.TXT"),
            ("ab.txt", "a"),
            ("ab.txt", "NO/entry"),
            ("ab.txt", "a/2.txt/inside"),
            ("ab.txt", "ab.txt/x"),
            ("a", "a/b/c"),
            ("a", "A/c"),
            ("a", "no"),
            ("ab.txt", ".."),
            ("ab.txt", "x/../y"),
            ("ab.txt", "CON"),
            ("ab.txt", ""),
            ("ab.txt", "/x"),
            ("ab.txt", r"x\y"),
            ("ab.txt", "x "),
        ] {
            let result = planned(&OLD, &changes(&[], &[(from, to)]), &[]);
            assert!(matches!(&result, Err(Error::BadName(name)) if name == to), "{to}: {result:?}");
        }
        for changes in [changes(&["x"], &[]), changes(&["a"], &[("a/b", "c")]), changes(&[""], &[])]
        {
            assert!(matches!(planned(&OLD, &changes, &[]), Err(Error::NoSuchEntry(_))));
        }
    }

    #[test]
    fn no_name_is_there_twice() {
        let (keep, replace) = (Changes::default(), Changes { replace: true, ..Default::default() });
        let old = ["Pictures/photo.JPG", "Pictures/2.jpg", "x"];
        let new = ["PICTURES/", "PICTURES/Photo.jpg", "PICTURES/3.jpg", "new/", "New/4.jpg"];
        let result = planned(&old, &keep, &new);
        let want = [PathBuf::from("Pictures/Photo.jpg")];
        assert!(matches!(&result, Err(Error::WouldOverwrite(files)) if *files == want));
        let want = "Pictures/2.jpg x + Pictures/Photo.jpg Pictures/3.jpg new new/4.jpg";
        assert_eq!(planned(&old, &replace, &new).unwrap(), want);
        // What is deleted is in nobody's way.
        let changes = changes(&["pictures/photo.jpg"], &[]);
        assert_eq!(planned(&old, &changes, &new).unwrap(), want);
    }

    /// Replacing a folder by a file would delete everything in it.
    #[test]
    fn a_file_and_a_folder_never_replace_each_other() {
        let changes = Changes { replace: true, ..Default::default() };
        for new in ["A", "NO", "ab.TXT/", "ab.txt/x", "ab.txt/x/"] {
            let result = planned(&OLD, &changes, &[new]);
            assert!(matches!(result, Err(Error::BadName(_))), "{new}: {result:?}");
        }
        for folder in ["..", "x:y", "a//b", "a/"] {
            let changes = Changes { add: vec![("x".into(), folder.into())], ..Default::default() };
            let result = planned(&OLD, &changes, &[]);
            assert!(matches!(result, Err(Error::BadName(_))), "{folder}: {result:?}");
        }
    }

    #[test]
    fn a_full_drive_leaves_the_old_archive() {
        let dir = tempfile::tempdir().unwrap();
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = dir.path().join("a.zip");
        fs::copy(sample.join("tests/fixtures/zip/nanazip-deflate.zip"), &path).unwrap();
        let before = fs::read(&path).unwrap();
        let archive = Archive::open(&path).unwrap();
        let opts = PackOptions::new(crate::Mode::Fast);
        let full =
            |_: &Archive, _: Plan, out: &mut dyn Target, _: &PackOptions, _: &dyn Progress| {
                out.write_all(&[1; 2_500_000])?;
                Err(io::Error::from_raw_os_error(112).into())
            };
        let result = change_with(&archive, &Changes::default(), &opts, &(), &full);
        assert!(matches!(&result, Err(Error::Io { source, .. })
            if source.kind() == io::ErrorKind::StorageFull));
        // Nor does it get lost if something is wrong with the new one.
        let wrong = |old: &Archive,
                     plan: Plan,
                     out: &mut dyn Target,
                     opts: &PackOptions,
                     p: &dyn Progress| {
            let written = rewrite(old, plan, out, opts, p)?;
            out.seek(io::SeekFrom::Start(4000))?;
            out.write_all(b"wrong")?;
            Ok(written)
        };
        let result = change_with(&archive, &Changes::default(), &opts, &(), &wrong);
        assert!(matches!(result, Err(Error::Damaged(_))), "{result:?}");
        assert!(fs::read(&path).unwrap() == before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

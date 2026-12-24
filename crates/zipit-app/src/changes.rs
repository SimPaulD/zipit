//! The changes to an open archive that aren't saved yet, and what is in it with them.
//!
//! Paths are the ones that the list shows: a renamed folder and everything in it already
//! have the new name. Names that differ only in case are different files on Linux, so a path
//! means only what is spelled like it.

use std::borrow::Cow;
use std::collections::hash_map::Entry as Place;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zipit_core::format::{Entry, EntryKind};
use zipit_core::names::another_name_if;
use zipit_core::safe_path::{fold_case, safe_join};
use zipit_core::scan::{ItemKind, ScanItem};
use zipit_core::{Changes, Error, Result, check_changes};

use crate::picks::Picks;

#[derive(Default)]
pub struct Unsaved {
    now: Edits,
    /// What it was before each change.
    before: Vec<Edits>,
    count: u64,
}

/// In any order. Cheap to copy.
#[derive(Clone, Default)]
struct Edits {
    /// The numbers of entries. With a folder, everything in it is here too.
    deleted: Arc<HashSet<usize>>,
    /// By the path in the archive.
    renamed: Arc<BTreeMap<String, Renamed>>,
    added: Arc<Vec<Added>>,
}

#[derive(Clone)]
struct Renamed {
    /// The path in the archive.
    from: String,
    name: String,
}

#[derive(Clone)]
struct Added {
    item: ScanItem,
    /// A file of the archive was deleted for it.
    replaces: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Kept,
    Deleted,
    Added,
}

/// A file or folder that is in the archive, or will be.
pub struct Line<'a> {
    pub path: Cow<'a, str>,
    pub bytes: u64,
    pub folder: bool,
    pub mark: Mark,
}

/// Where the content of a file is.
#[derive(Debug, PartialEq)]
pub enum Content {
    /// The path in the archive.
    Archive(String),
    Disk(PathBuf),
}

/// What is going to be added, with its place in the archive.
#[derive(Debug, Default)]
pub struct ToAdd {
    new: Vec<ScanItem>,
    /// Files with names that are there already.
    taken: Vec<Taken>,
}

#[derive(Debug)]
struct Taken {
    item: ScanItem,
    /// The paths of what has its name. An archive from Linux may have `README` and `readme`.
    by: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IfTaken {
    Skip,
    Rename,
    Replace,
}

impl ToAdd {
    /// The names to ask about.
    pub fn taken(&self) -> impl ExactSizeIterator<Item = &str> {
        let names = self.taken.iter().flat_map(|Taken { item, by }| match &by[..] {
            [_] => vec![&*item.stored],
            all => all.iter().map(|path| &**path).collect(),
        });
        names.collect::<Vec<_>>().into_iter()
    }
}

impl Unsaved {
    /// How many changes there are. A folder with everything in it is one.
    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn lines<'a>(&'a self, entries: &'a [Entry]) -> impl Iterator<Item = Line<'a>> {
        self.now.lines(entries)
    }

    /// The last name in the archive of what was renamed, by its new path.
    pub fn old_names(&self) -> HashMap<String, &str> {
        let renamed = self.now.renamed.values();
        renamed.map(|one| (self.now.path(&one.from).into_owned(), last(&one.from))).collect()
    }

    /// For the engine.
    pub fn to_save(&self, entries: &[Entry]) -> Changes {
        self.now.to_save(entries)
    }

    /// Deletes what is picked, or this if nothing is.
    pub fn delete(&mut self, entries: &[Entry], picks: &Picks, path: Option<&str>) -> Result<()> {
        let names: HashSet<String> = match path {
            _ if !picks.is_empty() => {
                let picked = |line: &Line| picks.takes(&line.path, line.folder);
                self.lines(entries).filter(picked).map(|line| line.path.into_owned()).collect()
            }
            Some(path) => [path.to_owned()].into(),
            None => return Ok(()),
        };
        let mut edits = self.now.clone();
        edits.delete(entries, &names);
        self.set(entries, edits)
    }

    /// Gives a file or folder another name in the same folder.
    pub fn rename(&mut self, entries: &[Entry], path: &str, name: &str) -> Result<()> {
        if name.contains(['/', '\\']) || safe_join(Path::new(""), name).is_err() {
            // Not a path that could be allowed.
            return Err(Error::BadName(name.replace('/', r"\")));
        }
        let mut edits = self.now.clone();
        if let Some(from) = edits.in_archive(entries, path) {
            let renamed = Arc::make_mut(&mut edits.renamed);
            if last(&from) == name {
                renamed.remove(&from);
            } else {
                renamed.insert(from.clone(), Renamed { from, name: name.to_owned() });
            }
        }
        edits.move_added(path, &join(above(path), name));
        self.set(entries, edits)
    }

    /// Takes back what the list says about this line.
    pub fn undo(&mut self, entries: &[Entry], path: &str) -> Result<()> {
        let mut edits = self.now.clone();
        let (mut kept, mut added) = (false, false);
        for line in self.lines(entries).filter(|line| is_in(&line.path, path)) {
            kept |= line.mark == Mark::Kept;
            added |= line.mark == Mark::Added;
        }
        if kept {
            if let Some(from) = edits.in_archive(entries, path) {
                Arc::make_mut(&mut edits.renamed).remove(&from);
                edits.move_added(path, &join(above(path), last(&from)));
            }
        } else if added {
            let is_undone = |added: &Added| is_in(&added.item.stored, path);
            let (undone, rest) = edits.added.iter().cloned().partition(is_undone);
            let undone: Vec<Added> = undone;
            edits.added = Arc::new(rest);
            for one in undone.iter().filter(|added| added.replaces) {
                edits.restore(entries, &one.item.stored);
            }
        } else {
            edits.restore(entries, path);
        }
        self.set(entries, edits)
    }

    /// Goes back to what was before the last change.
    pub fn undo_last(&mut self, entries: &[Entry]) {
        if let Some(edits) = self.before.pop() {
            (self.count, self.now) = (edits.count(entries), edits);
        }
    }

    /// Leaves the archive as it is. This can be undone like any change.
    pub fn discard(&mut self, entries: &[Entry]) -> Result<()> {
        self.set(entries, Edits::default())
    }

    /// Finds the place of items that were listed for a folder of the archive.
    pub fn place(&self, entries: &[Entry], items: Vec<ScanItem>) -> Result<ToAdd> {
        // How each folder is spelled, and where each file comes from if it is new.
        let mut folders: HashMap<String, String> = HashMap::new();
        let mut spelled: HashSet<String> = HashSet::new();
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        for line in self.lines(entries).filter(|line| line.mark != Mark::Deleted) {
            let mut folder = if line.folder { &*line.path } else { above(&line.path) };
            while !folder.is_empty() {
                if !spelled.insert(folder.to_owned()) {
                    break;
                }
                folders.entry(fold_case(folder)).or_insert_with(|| folder.to_owned());
                folder = above(folder);
            }
            if !line.folder {
                let path = line.path.into_owned();
                files.entry(fold_case(&path)).or_default().push(path);
            }
        }
        let deleted = self.lines(entries).filter(|line| line.mark == Mark::Deleted);
        let gone: HashSet<_> = deleted.map(|line| line.path).collect();
        let added = self.now.added.iter();
        let sources: HashMap<_, _> =
            added.map(|added| (fold_case(&added.item.stored), &added.item.source)).collect();
        let mut to_add = ToAdd::default();
        for mut item in items {
            let mut path = String::new();
            for part in above(&item.stored).split('/').filter(|part| !part.is_empty()) {
                path = join(&path, part);
                let folded = fold_case(&path);
                if files.contains_key(&folded) {
                    return Err(Error::BadName(path));
                }
                if spelled.contains(&path) {
                    continue;
                }
                path = folders.entry(folded).or_insert(path).clone();
            }
            item.stored = join(&path, last(&item.stored));
            let folded = fold_case(&item.stored);
            let is_folder = item.kind == ItemKind::Dir;
            if if is_folder { files.contains_key(&folded) } else { folders.contains_key(&folded) } {
                return Err(Error::BadName(item.stored));
            } else if is_folder {
                if let Place::Vacant(place) = folders.entry(folded) {
                    place.insert(item.stored.clone());
                    to_add.new.push(item);
                }
            } else if let Some(there) = files
                .get(&folded)
                .filter(|there| there.contains(&item.stored) || !gone.contains(&*item.stored))
            {
                if sources.get(&folded).is_none_or(|source| **source != item.source) {
                    let same = there.iter().find(|path| **path == item.stored);
                    let by = same.map_or_else(|| there.clone(), |path| vec![path.clone()]);
                    to_add.taken.push(Taken { item, by });
                }
            } else {
                files.insert(folded, vec![item.stored.clone()]);
                to_add.new.push(item);
            }
        }
        Ok(to_add)
    }

    pub fn add(&mut self, entries: &[Entry], to_add: ToAdd, if_taken: IfTaken) -> Result<()> {
        let ToAdd { new, mut taken } = to_add;
        let mut edits = self.now.clone();
        match if_taken {
            IfTaken::Skip => taken.clear(),
            IfTaken::Replace => {
                let names = taken.iter().flat_map(|taken| taken.by.iter().cloned()).collect();
                edits.delete(entries, &names);
            }
            IfTaken::Rename => {
                let there = self.lines(entries).filter(|line| line.mark != Mark::Deleted);
                let mut names: HashSet<_> = there.map(|line| fold_case(&line.path)).collect();
                names.extend(new.iter().map(|item| fold_case(&item.stored)));
                for Taken { item, .. } in &mut taken {
                    let folder = above(&item.stored);
                    let in_folder = |name: &Path| join(folder, &name.to_string_lossy());
                    let is_free = |name: &Path| !names.contains(&fold_case(&in_folder(name)));
                    let free = another_name_if(Path::new(last(&item.stored)), is_free);
                    item.stored = in_folder(&free);
                    names.insert(fold_case(&item.stored));
                }
            }
        }
        let new = new.into_iter().map(|item| Added { item, replaces: false });
        let replaces = if_taken == IfTaken::Replace;
        let taken = taken.into_iter().map(|taken| Added { item: taken.item, replaces });
        Arc::make_mut(&mut edits.added).extend(new.chain(taken));
        self.set(entries, edits)
    }

    pub fn content(&self, entries: &[Entry], path: &str) -> Option<Content> {
        let added = self.now.added.iter().find(|added| added.item.stored == path);
        if let Some(added) = added {
            return Some(Content::Disk(added.item.source.clone()));
        }
        let has_name = |(_, entry): &(usize, &Entry)| self.now.path(&entry.path) == path;
        let mut found = entries.iter().enumerate().filter(has_name);
        let first = found.next()?;
        let kept = |(number, _): &(usize, &Entry)| !self.now.deleted.contains(number);
        let (_, entry) = if kept(&first) { first } else { found.find(kept).unwrap_or(first) };
        Some(Content::Archive(entry.path.clone()))
    }

    /// This folder, or the nearest one above that is still there.
    pub fn nearest(&self, entries: &[Entry], folder: &str) -> String {
        let mut folder = folder;
        while !folder.is_empty() {
            let is_there = |line: Line| {
                is_in(&line.path, folder) && (line.folder || line.path.len() > folder.len())
            };
            if self.lines(entries).any(is_there) {
                break;
            }
            folder = above(folder);
        }
        folder.to_owned()
    }

    /// Nothing changes if these don't fit together.
    fn set(&mut self, entries: &[Entry], edits: Edits) -> Result<()> {
        if edits.is_like(&self.now) {
            return Ok(());
        }
        check_changes(entries, &edits.to_save(entries))?;
        self.count = edits.count(entries);
        self.before.push(std::mem::replace(&mut self.now, edits));
        Ok(())
    }
}

impl Edits {
    fn is_like(&self, other: &Self) -> bool {
        let renamed = |edits: &Self| -> Vec<_> {
            edits.renamed.values().map(|one| (one.from.clone(), one.name.clone())).collect()
        };
        self.deleted == other.deleted
            && self.added.len() == other.added.len()
            && self.added.iter().zip(&*other.added).all(|(a, b)| a.item == b.item)
            && renamed(self) == renamed(other)
    }

    fn lines<'a>(&'a self, entries: &'a [Entry]) -> impl Iterator<Item = Line<'a>> {
        let old = entries.iter().enumerate().map(|(number, entry)| Line {
            path: self.path(&entry.path),
            bytes: if let EntryKind::File { size, .. } = entry.kind { size } else { 0 },
            folder: entry.kind == EntryKind::Dir,
            mark: if self.deleted.contains(&number) { Mark::Deleted } else { Mark::Kept },
        });
        let new = self.added.iter().map(|Added { item, .. }| Line {
            path: Cow::Borrowed(&item.stored),
            bytes: if let ItemKind::File { size, .. } = item.kind { size } else { 0 },
            folder: item.kind == ItemKind::Dir,
            mark: Mark::Added,
        });
        old.chain(new)
    }

    /// The new path of something with this path in the archive.
    fn path<'a>(&self, path: &'a str) -> Cow<'a, str> {
        if self.renamed.is_empty() {
            return Cow::Borrowed(path);
        }
        let mut parts = Vec::new();
        let ends = path.match_indices('/').map(|(end, _)| end).chain([path.len()]);
        for (part, end) in path.split('/').zip(ends) {
            let renamed = path.get(..end).and_then(|path| self.renamed.get(path));
            parts.push(renamed.map_or(part, |renamed| &renamed.name));
        }
        Cow::Owned(parts.join("/"))
    }

    /// The path in the archive of something that isn't deleted.
    fn in_archive(&self, entries: &[Entry], path: &str) -> Option<String> {
        let is_it = |(number, entry): &(usize, &Entry)| {
            !self.deleted.contains(number) && is_in(&self.path(&entry.path), path)
        };
        let (_, entry) = entries.iter().enumerate().find(is_it)?;
        let levels = path.split('/').count();
        Some(entry.path.split('/').take(levels).collect::<Vec<_>>().join("/"))
    }

    /// Deletes everything with one of these names, or in a folder with one.
    fn delete(&mut self, entries: &[Entry], names: &HashSet<String>) {
        let is_named = |path: &str| {
            let ends = path.match_indices('/').map(|(end, _)| end).chain([path.len()]);
            { ends }.any(|end| path.get(..end).is_some_and(|name| names.contains(name)))
        };
        let numbers = (0..).zip(entries).filter(|(_, entry)| is_named(&self.path(&entry.path)));
        let numbers: Vec<usize> = numbers.map(|(number, _)| number).collect();
        Arc::make_mut(&mut self.deleted).extend(numbers);
        Arc::make_mut(&mut self.added).retain(|added| !is_named(&added.item.stored));
    }

    /// Brings back everything with this name, and the folders it is in. What was replaced may
    /// have been spelled in another way.
    fn restore(&mut self, entries: &[Entry], name: &str) {
        let path = |number: &usize| entries.get(*number).map(|entry| self.path(&entry.path));
        let mut deleted = self.deleted.iter().filter_map(path);
        let is_exact = deleted.any(|path| is_in(&path, name));
        let folded = fold_case(name);
        let is_back = |number: &usize| {
            let Some(path) = path(number) else { return false };
            let is_same = match is_exact {
                true => is_in(&path, name),
                false => is_in(&fold_case(&path), &folded),
            };
            is_same || is_in(name, &path)
        };
        let back: HashSet<_> = self.deleted.iter().copied().filter(is_back).collect();
        let deleted = Arc::make_mut(&mut self.deleted);
        deleted.retain(|number| !back.contains(number));
    }

    /// What was added to a folder goes with it when it gets another name.
    fn move_added(&mut self, from: &str, to: &str) {
        let levels = from.split('/').count();
        if !self.added.iter().any(|added| is_in(&added.item.stored, from)) {
            return;
        }
        for Added { item, .. } in Arc::make_mut(&mut self.added) {
            if is_in(&item.stored, from) {
                let inside = item.stored.split('/').skip(levels);
                item.stored = [to].into_iter().chain(inside).collect::<Vec<_>>().join("/");
            }
        }
    }

    fn to_save(&self, entries: &[Entry]) -> Changes {
        let deleted = |(number, _): &(usize, &Entry)| self.deleted.contains(number);
        let (deleted, kept): (Vec<_>, Vec<_>) = entries.iter().enumerate().partition(deleted);
        // Names of what is deleted don't matter any more.
        let matters = |one: &&Renamed| kept.iter().any(|(_, entry)| is_in(&entry.path, &one.from));
        let mut renamed: Vec<_> = self.renamed.values().filter(matters).collect();
        renamed.sort_by_key(|one| one.from.split('/').count());
        let rename = match &renamed[..] {
            [one] => vec![(one.from.clone(), self.path(&one.from).into_owned())],
            // Two files may swap their names, so all of them get out of the way first.
            _ => {
                let mut mark = "zipit-renames".to_owned();
                while entries.iter().any(|entry| fold_case(&entry.path).contains(&fold_case(&mark)))
                {
                    mark.push('-');
                }
                let between = |number: usize| format!("{mark}{number}");
                let away = renamed.iter().enumerate().rev().map(|(number, one)| {
                    (one.from.clone(), join(above(&one.from), &between(number)))
                });
                let back = renamed.iter().enumerate().map(|(number, one)| {
                    let to = self.path(&one.from).into_owned();
                    (join(above(&to), &between(number)), to)
                });
                away.chain(back).collect()
            }
        };
        Changes {
            delete: deleted.into_iter().map(|(_, entry)| entry.path.clone()).collect(),
            rename,
            add_as: self.added.iter().map(|added| added.item.clone()).collect(),
            ..Changes::default()
        }
    }

    fn count(&self, entries: &[Entry]) -> u64 {
        let (mut kept, mut changed) = (Vec::new(), Vec::new());
        for line in self.lines(entries) {
            let list = if line.mark == Mark::Kept { &mut kept } else { &mut changed };
            list.push(fold_case(&line.path));
        }
        let mut there: HashSet<&str> = HashSet::new();
        for path in &kept {
            let mut path = &**path;
            while !path.is_empty() && there.insert(path) {
                path = above(path);
            }
        }
        // Each stands for the largest folder in which nothing is as it was.
        let tops: HashSet<&str> = changed
            .iter()
            .map(|path| {
                let mut top = &**path;
                while !above(top).is_empty() && !there.contains(above(top)) {
                    top = above(top);
                }
                top
            })
            .collect();
        let is_there = |one: &&Renamed| there.contains(&*fold_case(&self.path(&one.from)));
        (tops.len() + self.renamed.values().filter(is_there).count()) as u64
    }
}

/// Whether this path is that folder, or something in it.
fn is_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The folder of this path, or nothing.
fn above(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zipit_core::scan::FileKind;

    const OLD: [&str; 7] = ["a/", "a/1", "a/2", "a/b/", "a/b/3", "c/4", "5"];

    fn entries(paths: &[&str]) -> Vec<Entry> {
        let entry = |path: &&str| Entry {
            path: path.trim_end_matches('/').to_owned(),
            kind: match path.ends_with('/') {
                true => EntryKind::Dir,
                false => EntryKind::File { size: 1, runs: vec![] },
            },
            modified_ns: 0,
            readonly: false,
            hidden: false,
        };
        paths.iter().map(entry).collect()
    }

    /// `D:\` and the name is where it comes from.
    fn items(paths: &[&str]) -> Vec<ScanItem> {
        let item = |path: &&str| ScanItem {
            source: format!(r"D:\{}", last(path.trim_end_matches('/'))).into(),
            stored: path.trim_end_matches('/').to_owned(),
            kind: match path.ends_with('/') {
                true => ItemKind::Dir,
                false => ItemKind::File { size: 2, kind: FileKind::Other },
            },
            modified_ns: 0,
            readonly: false,
            hidden: false,
        };
        paths.iter().map(item).collect()
    }

    /// Everything with its mark: `-` is deleted and `+` is new.
    fn seen(unsaved: &Unsaved, entries: &[Entry]) -> String {
        let text = |line: Line| match line.mark {
            Mark::Kept => line.path.into_owned(),
            Mark::Deleted => format!("-{}", line.path),
            Mark::Added => format!("+{}", line.path),
        };
        unsaved.lines(entries).map(text).collect::<Vec<_>>().join(" ")
    }

    fn delete(unsaved: &mut Unsaved, entries: &[Entry], path: &str) {
        unsaved.delete(entries, &Picks::default(), Some(path)).unwrap();
    }

    fn add(unsaved: &mut Unsaved, entries: &[Entry], paths: &[&str], if_taken: IfTaken) {
        let to_add = unsaved.place(entries, items(paths)).unwrap();
        unsaved.add(entries, to_add, if_taken).unwrap();
    }

    #[test]
    fn a_folder_with_everything_in_it_is_one_change() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        delete(&mut unsaved, &old, "a");
        assert_eq!(seen(&unsaved, &old), "-a -a/1 -a/2 -a/b -a/b/3 c/4 5");
        assert_eq!(unsaved.count(), 1);
        // Folders need not be listed themselves.
        delete(&mut unsaved, &old, "c");
        assert_eq!(unsaved.count(), 2);
        // Twice is not more.
        delete(&mut unsaved, &old, "a/1");
        assert_eq!(unsaved.count(), 2);
        // The folders of what comes back do too, but nothing else in them.
        unsaved.undo(&old, "a/b/3").unwrap();
        assert_eq!(seen(&unsaved, &old), "a -a/1 -a/2 a/b a/b/3 -c/4 5");
        assert_eq!(unsaved.count(), 3);
        assert_eq!(unsaved.to_save(&old).delete, ["a/1", "a/2", "c/4"]);
        for count in [2, 1, 0, 0] {
            unsaved.undo_last(&old);
            assert_eq!(unsaved.count(), count);
        }
        assert_eq!(seen(&unsaved, &old), "a a/1 a/2 a/b a/b/3 c/4 5");
    }

    #[test]
    fn names_that_differ_only_in_case() {
        let old = entries(&["README", "readme", "Docs/", "Docs/1", "docs/", "docs/1"]);
        let mut unsaved = Unsaved::default();
        delete(&mut unsaved, &old, "readme");
        delete(&mut unsaved, &old, "Docs");
        unsaved.rename(&old, "docs", "x").unwrap();
        assert_eq!(seen(&unsaved, &old), "README -readme -Docs -Docs/1 x x/1");
        assert_eq!(unsaved.to_save(&old).rename, [("docs".into(), "x".into())]);
        unsaved.undo(&old, "readme").unwrap();
        unsaved.undo(&old, "x").unwrap();
        assert_eq!(seen(&unsaved, &old), "README readme -Docs -Docs/1 docs docs/1");
        unsaved.discard(&old).unwrap();
        delete(&mut unsaved, &old, "README");
        delete(&mut unsaved, &old, "readme");
        unsaved.undo(&old, "readme").unwrap();
        assert_eq!(seen(&unsaved, &old), "-README readme Docs Docs/1 docs docs/1");
        unsaved.discard(&old).unwrap();
        // Only the one with this name is replaced, and comes back.
        add(&mut unsaved, &old, &["readme", "docs/2"], IfTaken::Replace);
        assert_eq!(seen(&unsaved, &old), "README -readme Docs Docs/1 docs docs/1 +docs/2 +readme");
        unsaved.undo(&old, "readme").unwrap();
        assert_eq!(seen(&unsaved, &old), "README readme Docs Docs/1 docs docs/1 +docs/2");
        unsaved.discard(&old).unwrap();
        // What was deleted can be added again, and the other one stays.
        delete(&mut unsaved, &old, "readme");
        let to_add = unsaved.place(&old, items(&["readme"])).unwrap();
        assert_eq!(to_add.taken().len(), 0);
        unsaved.add(&old, to_add, IfTaken::Skip).unwrap();
        assert_eq!(seen(&unsaved, &old), "README -readme Docs Docs/1 docs docs/1 +readme");
        unsaved.discard(&old).unwrap();
        // The question names all that would go.
        let to_add = unsaved.place(&old, items(&["ReadMe"])).unwrap();
        assert_eq!(to_add.taken().collect::<Vec<_>>(), ["README", "readme"]);
        unsaved.add(&old, to_add, IfTaken::Replace).unwrap();
        assert_eq!(seen(&unsaved, &old), "-README -readme Docs Docs/1 docs docs/1 +ReadMe");
    }

    #[test]
    fn what_is_picked_is_deleted() {
        let old = entries(&OLD);
        let (mut unsaved, mut picks) = (Unsaved::default(), Picks::default());
        picks.set("a", true);
        picks.set("a/b/3", false);
        unsaved.delete(&old, &picks, Some("5")).unwrap();
        assert_eq!(seen(&unsaved, &old), "a -a/1 -a/2 a/b a/b/3 c/4 5");
    }

    #[test]
    fn everything_in_a_renamed_folder_moves_with_it() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        add(&mut unsaved, &old, &["a/b/new"], IfTaken::Skip);
        unsaved.rename(&old, "a/b", "x").unwrap();
        unsaved.rename(&old, "a", "y").unwrap();
        unsaved.rename(&old, "y/x/3", "z").unwrap();
        assert_eq!(seen(&unsaved, &old), "y y/1 y/2 y/x y/x/z c/4 5 +y/x/new");
        assert_eq!(unsaved.count(), 4);
        let names = unsaved.old_names();
        assert_eq!((names["y"], names["y/x"], names["y/x/z"]), ("a", "b", "3"));
        assert_eq!(unsaved.content(&old, "y/x/z"), Some(Content::Archive("a/b/3".into())));
        assert_eq!(unsaved.content(&old, "y/x/new"), Some(Content::Disk(r"D:\new".into())));
        assert_eq!(unsaved.content(&old, "a/b/3"), None);
        assert_eq!(unsaved.nearest(&old, "y/x"), "y/x");
        assert_eq!(unsaved.nearest(&old, "y/b/gone"), "y");
        // In any order.
        unsaved.undo(&old, "y").unwrap();
        assert_eq!(seen(&unsaved, &old), "a a/1 a/2 a/x a/x/z c/4 5 +a/x/new");
        // Its own old name means that nothing changed.
        unsaved.rename(&old, "a/x", "b").unwrap();
        unsaved.rename(&old, "a/b/z", "3").unwrap();
        unsaved.rename(&old, "a/b/new", "newer").unwrap();
        assert_eq!(unsaved.count(), 1);
        assert!(unsaved.to_save(&old).rename.is_empty());
        assert_eq!(unsaved.to_save(&old).add_as[0].stored, "a/b/newer");
    }

    #[test]
    fn two_files_can_swap_their_names() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        for (from, to) in [("a/1", "tmp"), ("a/2", "1"), ("a/tmp", "2"), ("a", "c2")] {
            unsaved.rename(&old, from, to).unwrap();
        }
        assert_eq!(seen(&unsaved, &old), "c2 c2/2 c2/1 c2/b c2/b/3 c/4 5");
        // It goes through what the engine will do with it.
        assert!(check_changes(&old, &unsaved.to_save(&old)).is_ok());
        // Alone, this would give two files the same name.
        assert!(matches!(unsaved.undo(&old, "c2/2"), Err(Error::BadName(_))));
        assert_eq!(unsaved.count(), 3);
    }

    #[test]
    fn impossible_names_change_nothing() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        for name in ["2", "B", "", "x/y", r"x\y", "..", "nul", "a?"] {
            let result = unsaved.rename(&old, "a/1", name);
            assert!(matches!(result, Err(Error::BadName(_))), "{name}: {result:?}");
        }
        assert_eq!((unsaved.count(), unsaved.before.len()), (0, 0));
        // Only another case.
        unsaved.rename(&old, "a", "A").unwrap();
        assert_eq!(unsaved.to_save(&old).rename, [("a".into(), "A".into())]);
        // What is deleted is in nobody's way.
        delete(&mut unsaved, &old, "A/2");
        unsaved.rename(&old, "A/1", "2").unwrap();
        assert_eq!(unsaved.count(), 3);
        assert_eq!(unsaved.content(&old, "A/2"), Some(Content::Archive("a/1".into())));
    }

    #[test]
    fn names_that_are_taken_are_found_before_anything_is_added() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        let new = ["A/", "A/1", "A/new", "A/B/", "A/B/3", "empty/"];
        let to_add = unsaved.place(&old, items(&new)).unwrap();
        // As the archive spells it.
        assert_eq!(to_add.taken().collect::<Vec<_>>(), ["a/1", "a/b/3"]);
        unsaved.add(&old, to_add, IfTaken::Skip).unwrap();
        assert_eq!(seen(&unsaved, &old), "a a/1 a/2 a/b a/b/3 c/4 5 +a/new +empty");
        assert_eq!(unsaved.count(), 2);
        unsaved.undo_last(&old);
        add(&mut unsaved, &old, &new, IfTaken::Rename);
        let want = "a a/1 a/2 a/b a/b/3 c/4 5 +a/new +empty +a/1 (2) +a/b/3 (2)";
        assert_eq!(seen(&unsaved, &old), want);
        unsaved.undo_last(&old);
        add(&mut unsaved, &old, &new, IfTaken::Replace);
        let want = "a -a/1 a/2 a/b -a/b/3 c/4 5 +a/new +empty +a/1 +a/b/3";
        assert_eq!(seen(&unsaved, &old), want);
        // A file that is replaced is one change, and taking it back brings back the old one.
        assert_eq!(unsaved.count(), 4);
        unsaved.undo(&old, "a/1").unwrap();
        assert_eq!(seen(&unsaved, &old), "a a/1 a/2 a/b -a/b/3 c/4 5 +a/new +empty +a/b/3");
        for wrong in ["5/", "5/x", "a", "C"] {
            let result = unsaved.place(&old, items(&[wrong]));
            assert!(matches!(result, Err(Error::BadName(_))), "{wrong}: {result:?}");
        }
    }

    #[test]
    fn a_file_added_twice_is_there_once() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        for _ in 0..2 {
            let to_add = unsaved.place(&old, items(&["a/x", "new/", "new/y"])).unwrap();
            assert_eq!(to_add.taken().len(), 0);
            unsaved.add(&old, to_add, IfTaken::Skip).unwrap();
        }
        assert_eq!((unsaved.count(), unsaved.before.len()), (2, 1));
        // Another one with this name replaces it, and then it can be taken back.
        let mut other = items(&["a/x"]);
        other[0].source = r"E:\x".into();
        let to_add = unsaved.place(&old, other).unwrap();
        unsaved.add(&old, to_add, IfTaken::Replace).unwrap();
        assert_eq!(unsaved.content(&old, "a/x"), Some(Content::Disk(r"E:\x".into())));
        assert_eq!(unsaved.count(), 2);
        delete(&mut unsaved, &old, "new");
        unsaved.undo(&old, "a/x").unwrap();
        assert_eq!(unsaved.count(), 0);
    }

    #[test]
    fn everything_can_be_discarded_and_that_can_be_undone() {
        let old = entries(&OLD);
        let mut unsaved = Unsaved::default();
        delete(&mut unsaved, &old, "a");
        unsaved.rename(&old, "5", "6").unwrap();
        unsaved.discard(&old).unwrap();
        assert_eq!((unsaved.count(), &*seen(&unsaved, &old)), (0, "a a/1 a/2 a/b a/b/3 c/4 5"));
        unsaved.undo_last(&old);
        assert_eq!(unsaved.count(), 2);
    }
}

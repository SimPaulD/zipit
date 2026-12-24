//! What is picked in the list of an open archive.

use std::collections::BTreeMap;
use std::iter;

use serde::Serialize;
use zipit_core::format::{Entry, EntryKind};
use zipit_core::words::count;

/// How much of a line in the list is picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Picked {
    #[default]
    None,
    /// Only a part of a folder.
    Some,
    All,
}

/// Rules about files and folders, of which the nearest one decides: a folder that is picked
/// without one of its files has two. "" stands for the whole archive.
#[derive(Clone, Debug, Default)]
pub struct Picks(BTreeMap<String, bool>);

impl Picks {
    /// Picks this and everything in it, or puts it back.
    pub fn set(&mut self, path: &str, on: bool) {
        let inside = format!("{path}/");
        self.0.retain(|name, _| !(path.is_empty() || name == path || name.starts_with(&inside)));
        if self.has(path) != on {
            self.0.insert(path.to_owned(), on);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has(&self, path: &str) -> bool {
        let folders = path.rmatch_indices('/').filter_map(|(end, _)| path.get(..end));
        let mut names = iter::once(path).chain(folders).chain([""]);
        names.find_map(|name| self.0.get(name).copied()).unwrap_or(false)
    }

    /// Whether this belongs to what is picked. The name of a folder would bring back what was
    /// taken out of it.
    pub fn takes(&self, path: &str, is_folder: bool) -> bool {
        let inside = format!("{path}/");
        let is_part = |(name, on): (&String, &bool)| !on && name.starts_with(&inside);
        self.has(path) && !(is_folder && self.0.iter().any(is_part))
    }

    /// The only line that is picked, if it is only one.
    pub fn single(&self) -> Option<&str> {
        let mut rules = self.0.iter();
        match (rules.next(), rules.next()) {
            (Some((path, true)), None) if !path.is_empty() => Some(path),
            _ => None,
        }
    }

    /// What to extract. Nothing stands for everything.
    pub fn names(&self, entries: &[Entry]) -> Vec<String> {
        self.picked(entries).into_iter().map(|entry| entry.path.clone()).collect()
    }

    /// Empty if everything is picked, or nothing.
    fn picked<'a>(&self, entries: &'a [Entry]) -> Vec<&'a Entry> {
        if self.is_empty() {
            return Vec::new();
        }
        let is_picked = |entry: &&Entry| self.takes(&entry.path, is_folder(entry));
        let picked: Vec<_> = entries.iter().filter(is_picked).collect();
        if picked.len() == entries.len() { Vec::new() } else { picked }
    }

    /// For the button that extracts it.
    pub fn label(&self, entries: &[Entry]) -> String {
        let picked = self.picked(entries);
        if picked.is_empty() {
            return "Extract all".to_owned();
        }
        let folders = picked.iter().filter(|entry| is_folder(entry)).count();
        match picked.len() - folders {
            0 => format!("Extract {}", count(folders as u64, "folder")),
            files => format!("Extract {}", count(files as u64, "file")),
        }
    }
}

fn is_folder(entry: &Entry) -> bool {
    matches!(entry.kind, EntryKind::Dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        let paths = ["a/", "a/1", "a/2", "a/b/", "a/b/3", "a/empty/", "ab/4", "5"];
        let entry = |path: &str| Entry {
            path: path.trim_end_matches('/').to_owned(),
            kind: match path.ends_with('/') {
                true => EntryKind::Dir,
                false => EntryKind::File { size: 1, runs: vec![] },
            },
            modified_ns: 0,
            readonly: false,
            hidden: false,
        };
        paths.map(entry).into()
    }

    #[test]
    fn the_nearest_rule_decides() {
        let all = entries();
        let mut picks = Picks::default();
        assert_eq!((picks.names(&all), &*picks.label(&all)), (vec![], "Extract all"));
        picks.set("a", true);
        assert_eq!(picks.names(&all), ["a", "a/1", "a/2", "a/b", "a/b/3", "a/empty"]);
        assert_eq!(picks.label(&all), "Extract 3 files");
        assert!(!picks.has("ab/4") && !picks.has("5"));
        // Without its name, or the file would come back.
        picks.set("a/b/3", false);
        assert_eq!(picks.names(&all), ["a/1", "a/2", "a/empty"]);
        picks.set("a/b", true);
        assert_eq!(picks.label(&all), "Extract 3 files");
        picks.set("a/b", false);
        picks.set("a/b/3", true);
        assert_eq!(picks.names(&all), ["a/1", "a/2", "a/b/3", "a/empty"]);
        picks.set("a", false);
        assert!(picks.is_empty());
    }

    #[test]
    fn only_a_single_line_can_get_another_name() {
        let mut picks = Picks::default();
        assert_eq!(picks.single(), None);
        picks.set("a", true);
        assert_eq!(picks.single(), Some("a"));
        picks.set("a/b", false);
        assert_eq!(picks.single(), None);
        picks.set("a/b", true);
        picks.set("5", true);
        assert_eq!(picks.single(), None);
        picks.set("", true);
        assert_eq!(picks.single(), None);
    }

    /// The folder itself is still picked then, but nothing of it is left.
    #[test]
    fn a_folder_without_any_of_its_files_is_not_picked() {
        let all = entries();
        let mut picks = Picks::default();
        picks.set("ab", true);
        picks.set("ab/4", false);
        assert_eq!((picks.names(&all), &*picks.label(&all)), (vec![], "Extract all"));
        // What is left is an empty folder.
        picks.set("a", true);
        for file in ["a/1", "a/2", "a/b/3"] {
            picks.set(file, false);
        }
        assert_eq!(
            (picks.names(&all), &*picks.label(&all)),
            (vec!["a/empty".into()], "Extract 1 folder")
        );
        // With something else picked, the button and the names agree too.
        picks.set("5", true);
        assert_eq!(picks.names(&all), ["a/empty", "5"]);
        assert_eq!(picks.label(&all), "Extract 1 file");
    }

    #[test]
    fn everything_at_once() {
        let all = entries();
        let mut picks = Picks::default();
        picks.set("a/1", true);
        picks.set("", true);
        assert_eq!((picks.names(&all), &*picks.label(&all)), (vec![], "Extract all"));
        picks.set("5", false);
        assert_eq!(picks.label(&all), "Extract 4 files");
        assert!(!picks.names(&all).contains(&"5".to_owned()));
        picks.set("", false);
        assert!(picks.is_empty());
        picks.set("a/empty", true);
        assert_eq!(picks.label(&all), "Extract 1 folder");
    }
}

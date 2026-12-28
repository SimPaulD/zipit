//! The program in front of a self-extracting archive. It shows one dialog and extracts what
//! is behind it, or the archive with its name beside it. It asks for no administrator
//! rights and makes no connections.
// No console window.
#![windows_subsystem = "windows"]

mod dialog;
mod work;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dialog::{Dialog, Id};
use work::{Outcome, Work};
use zipit_core::format::looks_like_archive;
use zipit_core::names::default_folder;
use zipit_core::words::{count, size};
use zipit_core::{Archive, Error, Existing, ExtractReport};

fn main() {
    dialog::use_only_libraries_of_windows();
    let program = std::env::current_exe().unwrap_or_default();
    let app = App::new(&program);
    dialog::run(app);
}

struct App {
    source: PathBuf,
    /// What the user calls it.
    name: String,
    /// None before the right password was entered.
    archive: Option<Arc<Archive>>,
    /// The archive can't be opened, and why.
    broken: Option<String>,
    /// Where the files are now.
    result: Option<PathBuf>,
    work: Option<Work>,
    /// Files exist already, and the user has to say what to do.
    asking: bool,
    /// What the licences are shown instead of.
    before_licences: Option<String>,
}

impl App {
    fn new(program: &Path) -> Self {
        let source = find_archive(program);
        let name = program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut app = Self {
            source: source.clone().unwrap_or_default(),
            name,
            archive: None,
            broken: None,
            result: None,
            work: None,
            asking: false,
            before_licences: None,
        };
        match source.map(|source| Archive::open_own(&source, None)) {
            Some(Ok(archive)) => app.archive = Some(Arc::new(archive)),
            Some(Err(Error::PasswordNeeded)) => {}
            Some(Err(error)) => app.broken = Some(sentence(&error)),
            None => {
                let name = |path: &Path| {
                    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
                };
                app.broken = Some(format!(
                    "{} is missing. It has to be in the same folder as {}.",
                    name(&program.with_extension("zipit")),
                    name(program)
                ));
            }
        }
        app
    }

    /// The dialog is about to be shown.
    fn begin(&mut self, dialog: &Dialog) {
        dialog.set_text(Id::Folder, &default_folder(&self.program_name()).display().to_string());
        for id in [Id::Progress, Id::Replace] {
            dialog.show(id, false);
        }
        if self.archive.is_some() || self.broken.is_some() {
            dialog.remove_password();
        }
        self.describe(dialog);
        if let Some(problem) = self.broken.clone() {
            self.say(dialog, &problem);
            self.close_only(dialog);
        } else {
            let first = if self.archive.is_some() { Id::Extract } else { Id::Password };
            dialog.focus(first);
        }
    }

    /// The folder is named after this, wherever the archive is.
    fn program_name(&self) -> PathBuf {
        std::env::current_exe().unwrap_or_else(|_| self.source.clone())
    }

    fn describe(&self, dialog: &Dialog) {
        let about = match &self.archive {
            Some(archive) => {
                let files = archive.entries().iter().filter(|e| e.file_size().is_some()).count();
                format!(
                    "{}: {}, {}",
                    self.name,
                    count(files as u64, "file"),
                    size(archive.total_size())
                )
            }
            None => self.name.clone(),
        };
        dialog.set_text(Id::About, &about);
    }

    /// Takes the place of the licences, too.
    fn say(&mut self, dialog: &Dialog, text: &str) {
        self.before_licences = None;
        dialog.show_scroll_bar(Id::Status, false);
        dialog.set_text(Id::Status, text);
    }

    /// Shows the licences, or what was there before.
    fn licences(&mut self, dialog: &Dialog) {
        if let Some(before) = self.before_licences.take() {
            return self.say(dialog, &before);
        }
        self.before_licences = Some(dialog.text(Id::Status).replace("\r\n", "\n"));
        dialog.show_scroll_bar(Id::Status, true);
        dialog.set_text(Id::Status, &licences());
    }

    /// Nothing is left to do but to close it.
    fn close_only(&self, dialog: &Dialog) {
        for id in [Id::Folder, Id::Browse, Id::Password] {
            dialog.enable(id, false);
        }
        if self.broken.is_some() {
            dialog.enable(Id::Extract, false);
        }
        dialog.set_text(Id::Cancel, "Close");
        dialog.focus(if self.broken.is_some() { Id::Cancel } else { Id::Extract });
    }

    /// A button was pressed. Returns whether the dialog can close.
    fn pressed(&mut self, dialog: &Dialog, id: Id) -> bool {
        match id {
            Id::Browse => {
                if let Some(chosen) = dialog.choose_folder() {
                    // One of its own, so that the files don't end up between others.
                    let folder = default_folder(&chosen.join(format!("{}.exe", self.name)));
                    dialog.set_text(Id::Folder, &folder.display().to_string());
                }
            }
            Id::Extract => match &self.result {
                Some(folder) => dialog.open(folder),
                None if self.asking => self.start(dialog, Existing::Skip),
                None => self.start(dialog, Existing::Stop),
            },
            Id::Licences => self.licences(dialog),
            Id::Replace => self.start(dialog, Existing::Overwrite),
            Id::Cancel => {
                if let Some(work) = &self.work {
                    work.stop();
                    self.say(dialog, "Stopping...");
                } else if self.asking {
                    self.ready(dialog, "");
                } else {
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn start(&mut self, dialog: &Dialog, existing: Existing) {
        if self.work.is_some() || self.broken.is_some() {
            return;
        }
        let folder = dialog.text(Id::Folder);
        let folder = folder.trim().trim_matches('"');
        if folder.is_empty() {
            self.say(dialog, "Choose a folder first.");
            return dialog.focus(Id::Folder);
        }
        let password = dialog.text(Id::Password);
        if self.archive.is_none() && password.is_empty() {
            self.say(dialog, "Enter the password first.");
            return dialog.focus(Id::Password);
        }
        let folder = std::path::absolute(folder).unwrap_or_else(|_| folder.into());
        self.asking = false;
        for id in [Id::Folder, Id::Browse, Id::Password, Id::Extract, Id::Licences] {
            dialog.enable(id, false);
        }
        dialog.show(Id::Replace, false);
        dialog.set_text(Id::Extract, "&Extract");
        self.say(dialog, "");
        dialog.set_progress(0);
        dialog.show(Id::Progress, true);
        dialog.focus(Id::Cancel);
        self.work = Some(Work::start(
            self.source.clone(),
            self.archive.clone(),
            password,
            folder,
            existing,
        ));
    }

    /// Everything can be changed again.
    fn ready(&mut self, dialog: &Dialog, status: &str) {
        self.asking = false;
        for id in [Id::Folder, Id::Browse, Id::Password, Id::Extract, Id::Licences] {
            dialog.enable(id, true);
        }
        dialog.show(Id::Replace, false);
        dialog.show(Id::Progress, false);
        dialog.set_text(Id::Extract, "&Extract");
        self.say(dialog, status);
        dialog.focus(Id::Extract);
    }

    /// Called several times a second.
    fn tick(&mut self, dialog: &Dialog) {
        let Some(work) = &self.work else { return };
        dialog.set_progress(work.thousandths());
        let Some((archive, outcome)) = work.outcome() else { return };
        let folder = work.folder.clone();
        self.work = None;
        if self.archive.is_none() && archive.is_some() {
            self.archive = archive;
            self.describe(dialog);
        }
        match outcome {
            Outcome::Done(report) => {
                self.ready(dialog, &summary(&report));
                self.result = Some(folder);
                dialog.set_text(Id::Extract, "&Open folder");
                self.close_only(dialog);
            }
            Outcome::Exists(files) => {
                let exist = if files.len() == 1 { "exists" } else { "exist" };
                let mut text = format!("{} already {exist}:", count(files.len() as u64, "file"));
                for file in files.iter().take(MOST_SHOWN) {
                    let name = file.strip_prefix(&folder).unwrap_or(file);
                    text += &format!("\n{}", name.display());
                }
                self.ready(dialog, &text);
                self.asking = true;
                dialog.set_text(Id::Extract, "&Keep mine");
                dialog.show(Id::Replace, true);
            }
            Outcome::Failed(Error::WrongPassword) => {
                self.ready(dialog, "That password is wrong.");
                dialog.focus(Id::Password);
            }
            Outcome::Failed(Error::Cancelled) => {
                self.ready(dialog, "Stopped. What was unfinished is deleted.");
            }
            Outcome::Failed(error) => self.ready(dialog, &sentence(&error)),
        }
    }
}

/// They are packed, because every self-extracting archive has them.
fn licences() -> String {
    const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/licences.zst"));
    let text = zstd::decode_all(PACKED).unwrap_or_default();
    String::from_utf8_lossy(&text).into_owned()
}

/// More would only be slow.
const MOST_SHOWN: usize = 100;

/// This program itself, or what has its name and ends in `.zipit` or `.zipit.001`.
fn find_archive(program: &Path) -> Option<PathBuf> {
    if looks_like_archive(program) {
        return Some(program.to_path_buf());
    }
    let beside = program.with_extension("zipit");
    let mut part = beside.clone().into_os_string();
    part.push(".001");
    [beside, part.into()].into_iter().find(|path| path.is_file())
}

fn summary(report: &ExtractReport) -> String {
    let mut text = format!("Extracted {}", count(report.files, "file"));
    if report.kept_existing > 0 {
        text += &format!(", and kept {}", count(report.kept_existing, "existing file"));
    }
    text.push('.');
    if !report.skipped.is_empty() {
        let was = if report.skipped.len() == 1 { "was" } else { "were" };
        text += &format!(" {} {was} left out:", count(report.skipped.len() as u64, "item"));
        for item in report.skipped.iter().take(MOST_SHOWN) {
            text += &format!("\n{}: {}", item.path.display(), plain(&item.reason));
        }
    }
    text
}

/// Without the number that Rust adds.
fn plain(error: &str) -> &str {
    error.split(" (os error").next().unwrap_or(error).trim_end_matches('.')
}

fn sentence(error: &Error) -> String {
    let text = match error {
        Error::NotEnoughSpace { needed, free } => {
            format!("there isn't enough space: {} needed, {} free", size(*needed), size(*free))
        }
        Error::OutputExists(path) => format!("{} is a file, not a folder", path.display()),
        other => other.to_string(),
    };
    let text = plain(&text);
    let mut letters = text.chars();
    letters
        .next()
        .map_or(String::new(), |first| format!("{}{}.", first.to_uppercase(), letters.as_str()))
}

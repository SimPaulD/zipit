//! Extracts beside the dialog.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use zipit_core::names::has_double_folder;
use zipit_core::{
    Archive, Error, Existing, ExtractOptions, ExtractReport, Password, Progress, extract, winfs,
};

pub enum Outcome {
    Done(ExtractReport),
    /// Nothing was changed.
    Exists(Vec<PathBuf>),
    Failed(Error),
}

type Finished = (Option<Arc<Archive>>, Outcome);

pub struct Work {
    pub folder: PathBuf,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    outcome: Mutex<Option<Finished>>,
}

impl Progress for Shared {
    fn update(&self, done: u64, total: u64, _packed: u64) {
        self.total.store(total, Ordering::Relaxed);
        self.done.fetch_max(done, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Work {
    /// Opens the archive with the password first, unless it is open already.
    pub fn start(
        source: PathBuf,
        archive: Option<Arc<Archive>>,
        password: String,
        folder: PathBuf,
        existing: Existing,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let work = Self { folder: folder.clone(), shared: shared.clone() };
        let password = Password::new(password);
        thread::spawn(move || {
            let _awake = winfs::keep_awake();
            let opened = match archive {
                Some(archive) => Ok(archive),
                None => Archive::open_own(&source, Some(&password)).map(Arc::new),
            };
            let finished = match opened {
                Ok(archive) => {
                    let outcome = run(&archive, &folder, existing, &shared);
                    (Some(archive), outcome)
                }
                Err(error) => (None, Outcome::Failed(error)),
            };
            *shared.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(finished);
        });
        work
    }

    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }

    pub fn thousandths(&self) -> u32 {
        let [done, total] =
            [&self.shared.done, &self.shared.total].map(|n| n.load(Ordering::Relaxed));
        (done as f64 / total.max(1) as f64 * 1000.0) as u32
    }

    /// Only once, when it has ended.
    pub fn outcome(&self) -> Option<Finished> {
        self.shared.outcome.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

fn run(archive: &Archive, folder: &Path, existing: Existing, shared: &Shared) -> Outcome {
    let without_top = has_double_folder(archive.entries(), folder);
    let options = ExtractOptions { without_top, existing, ..ExtractOptions::default() };
    match extract(archive, folder, &options, shared) {
        Ok(report) => Outcome::Done(report),
        Err(Error::WouldOverwrite(files)) => Outcome::Exists(files),
        Err(error) => Outcome::Failed(error),
    }
}

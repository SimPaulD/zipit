//! Several archives that were selected together and are extracted or tested one after another.

use std::collections::VecDeque;
use std::path::PathBuf;

use zipit_core::words::count;

use crate::jobs::Summary;
use crate::words::Message;

pub struct Several {
    left: VecDeque<PathBuf>,
    total: usize,
    /// Extract into the folder an archive is in, not into one of its own.
    pub here: bool,
    /// The archive it is at now.
    name: String,
    sum: Summary,
}

impl Several {
    pub fn new(archives: Vec<PathBuf>, here: bool, tested: bool) -> Self {
        let sum = Summary { tested, ..Summary::default() };
        Self { total: archives.len(), left: archives.into(), here, name: String::new(), sum }
    }

    pub fn next(&mut self) -> Option<PathBuf> {
        let next = self.left.pop_front()?;
        self.name = next.file_name().unwrap_or(next.as_os_str()).to_string_lossy().into_owned();
        Some(next)
    }

    /// Which one of how many.
    pub fn at(&self) -> String {
        format!("{} of {}", self.total - self.left.len(), self.total)
    }

    pub fn finished(&mut self, one: Summary) {
        let Self { sum, name, .. } = self;
        if sum.archives == 0 {
            sum.path = one.path;
        }
        sum.archives += 1;
        sum.files += one.files;
        sum.bytes += one.bytes;
        sum.kept += one.kept;
        sum.unchecked |= one.unchecked;
        let skipped = one.skipped.into_iter();
        sum.skipped.extend(skipped.map(|(file, reason)| (format!("{name}: {file}"), reason)));
    }

    pub fn failed(&mut self, Message { title, detail }: Message) {
        let reason = if detail.is_empty() { title } else { format!("{title}\n{detail}") };
        self.sum.failed.push((std::mem::take(&mut self.name), reason));
    }

    /// What came of all of them.
    pub fn finish(self) -> Result<Summary, Message> {
        if self.sum.archives > 0 || self.sum.tested {
            return Ok(self.sum);
        }
        let reasons = self.sum.failed.into_iter().map(|(name, reason)| format!("{name}: {reason}"));
        let detail = reasons.collect::<Vec<_>>().join("\n");
        Err(Message { title: "Nothing was extracted".to_owned(), detail })
    }

    pub fn stopped(self) -> Message {
        let (n, all) = (self.sum.archives, count(self.total as u64, "archive"));
        let was = if n == 1 { "was" } else { "were" };
        let done = if self.sum.tested { "tested" } else { "extracted" };
        let detail = format!("{n} of {all} {was} {done} completely.");
        Message { title: "Stopped".to_owned(), detail }
    }
}

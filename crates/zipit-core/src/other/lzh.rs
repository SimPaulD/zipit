//! `.lzh` and `.lha`, which were popular in Japan and on the Amiga.

use std::io::{self, Read, Seek, SeekFrom};

use delharc::decode::DecoderAny;
use delharc::header::ext::{EXT_HEADER_FILENAME, EXT_HEADER_PATH};
use delharc::header::ext::{EXT_HEADER_UNIX_TIME, EXT_HEADER_WINDOWS_TIME};
use delharc::{LhaDecodeReader, LhaError, LhaHeader};

use super::parts::Parts;
use super::tar::text;
use super::{
    CUT, List, NO_DATE, NOT_READABLE_YET, Opened, Password, Reader, Run, dos_date, in_parallel,
    problem, tidy,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on, winfs};

struct LzhReader {
    parts: Parts,
    /// In the order of the entries: the entry, its header, and where its data is.
    files: Vec<(usize, LhaHeader, u64)>,
}

pub(crate) fn open(mut parts: Parts, progress: &dyn Progress) -> Result<Opened> {
    let mut list = List::new();
    let mut files = Vec::new();
    for number in 0.. {
        go_on(progress)?;
        let header = match LhaHeader::read(&mut parts) {
            Ok(Some(header)) => header,
            Ok(None) => break,
            Err(e) => match problem(e.into()) {
                // What came before may be fine.
                Error::Damaged(_) if number > 0 => {
                    list.leave_out(parts.name(), CUT)?;
                    break;
                }
                e => return Err(e),
            },
        };
        let at = parts.stream_position().map_err(problem)?;
        let end = at.saturating_add(header.compressed_size);
        parts.seek(SeekFrom::Start(end)).map_err(problem)?;
        let name = name_of(&header);
        let (path, size) = (tidy(&name), header.original_size);
        let kind = match name.split_once('|') {
            _ if path.is_empty() => continue,
            // Unix can store links this way.
            Some((_, target)) if header.is_directory() => {
                EntryKind::Link { target: target.to_owned(), is_dir: false }
            }
            _ if header.is_directory() => EntryKind::Dir,
            _ if !DecoderAny::new_from_header(&header, io::empty()).is_supported() => {
                list.leave_out(&path, NOT_READABLE_YET)?;
                continue;
            }
            _ => EntryKind::File { size, runs: Vec::new() },
        };
        let path = match (&kind, path.split_once('|')) {
            (EntryKind::Link { .. }, Some((path, _))) => path.to_owned(),
            _ => path,
        };
        let is_file = matches!(kind, EntryKind::File { .. });
        let entry = list.add(Entry {
            path,
            kind,
            modified_ns: date_of(&header),
            readonly: header.msdos_attrs.is_read_only(),
            hidden: header.msdos_attrs.is_hidden(),
        })?;
        if is_file {
            files.push((entry, header, at));
        }
        if end > parts.len() {
            list.leave_out(parts.name(), CUT)?;
            break;
        }
    }
    list.find_link_types();
    let (entries, left_out) = (list.entries, list.left_out);
    let reader = Box::new(LzhReader { parts, files });
    Ok(Opened { size: None, entries, left_out, locked: false, reader })
}

/// With `/` between folders, and at the end of a folder.
fn name_of(header: &LhaHeader) -> String {
    let (mut folder, mut name) = (&[][..], &header.filename[..]);
    for extra in header.iter_extra() {
        match extra {
            [EXT_HEADER_FILENAME, rest @ ..] => name = rest,
            [EXT_HEADER_PATH, rest @ ..] => folder = rest,
            _ => {}
        }
    }
    // The Amiga puts a comment behind the name.
    let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
    // Newer headers have this byte between folders. In Japanese names, a `\` can be a part of
    // a letter, so those have to become text first.
    let parts = |bytes: &[u8]| {
        bytes.split(|&byte| byte == 0xff).map(|part| text(part).replace('\\', "/")).collect()
    };
    let (mut parts, name): (Vec<String>, Vec<String>) = (parts(folder), parts(name));
    if parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts.extend(name);
    parts.join("/")
}

fn date_of(header: &LhaHeader) -> i64 {
    let number = |bytes: &[u8]| bytes.first_chunk().map(|bytes| u32::from_le_bytes(*bytes));
    let seconds = |seconds: u32| i64::from(seconds) * 1_000_000_000;
    for extra in header.iter_extra() {
        let date = match extra {
            [EXT_HEADER_UNIX_TIME, rest @ ..] => number(rest).map(seconds),
            // When it was created, last changed, and last read.
            [EXT_HEADER_WINDOWS_TIME, rest @ ..] => {
                let changed = rest.get(8..).and_then(|rest| rest.first_chunk());
                changed.and_then(|date| winfs::file_time_to_ns(u64::from_le_bytes(*date)))
            }
            _ => None,
        };
        if let Some(date) = date {
            return date;
        }
    }
    match (header.level, &header.extended_area[..], header.last_modified) {
        (_, _, 0) => NO_DATE,
        (0, [b'U', 0, date @ ..], _) if date.len() >= 10 => number(date).map_or(NO_DATE, seconds),
        (0 | 1, _, date) => dos_date((date >> 16) as u16, date as u16),
        (_, _, date) => seconds(date),
    }
}

impl Reader for LzhReader {
    fn check(&self, _: &Password) -> Result<()> {
        Err(Error::WrongPassword)
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let files = wanted.iter().filter_map(|&entry| {
            let at = self.files.binary_search_by_key(&entry, |file| file.0).ok()?;
            self.files.get(at)
        });
        let files: Vec<_> = files.collect();
        in_parallel(
            run.threads.min(files.len()),
            &files,
            || (),
            |(), (entry, header, at)| {
                let mut data = self.parts.clone();
                data.seek(SeekFrom::Start(*at)).map_err(problem)?;
                let decoder = DecoderAny::new_from_header(header, data);
                let mut reader = LhaDecodeReader::default();
                reader.begin_with_header_and_decoder(header.clone(), decoder);
                run.deliver(&[*entry], &mut Checked(reader))
            },
        )
    }
}

/// Compares the checksum at the end.
struct Checked(LhaDecodeReader<Parts>);

impl Read for Checked {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buffer)?;
        if n == 0 && !buffer.is_empty() {
            self.0
                .crc_check()
                .map_err(|_: LhaError<_>| io::Error::other("its checksum is wrong"))?;
        }
        Ok(n)
    }
}

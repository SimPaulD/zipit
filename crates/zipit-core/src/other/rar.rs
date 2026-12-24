//! `.rar`, old and new. The library opens the files itself, since a split archive has a
//! header in every part.
//!
//! It hands out data by writing to something that it must own. So it runs on a thread of
//! its own, and the data comes here through a short queue.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use rars::extract_engine::{VolumeSet, walk_selected_volumes};
use rars::filename::decoded_name;
use rars::password_check::{PasswordVerdict, fits_any_member};
use rars::read_session::ReadSession;
use rars::{
    Archive, ArchiveFamily, ArchiveMember, ArchiveMemberDetail, ArchiveReadOptions, ArchiveReader,
    AttrSource, Error as RarError, ErrorKind, ExtractionErrorAction, ReadCancellation,
    TruncatedBlock, volume_name,
};

use super::parts::Parts;
use super::{
    CUT, DIFFERENT_PASSWORD, LONGEST_PATH, List, NO_DATE, NO_ORIGINAL, NOT_READABLE_YET, Opened,
    PIECE, Password, Reader, Run, TOO_BIG, TOO_SHORT, guarded, in_parallel, memory_limit, tidy,
};
use crate::format::{Entry, EntryKind};
use crate::{Error, Progress, Result, go_on};

type RarResult<T> = rars::Result<T>;

pub(crate) fn open(
    parts: Parts,
    password: Option<&Password>,
    progress: &dyn Progress,
) -> Result<Opened> {
    let (volumes, size, targets) = cancellable(progress, |token| {
        let options = ArchiveReadOptions::with_optional_password(password.map(bytes))
            .with_cancellation(token)
            .with_max_header_count(memory_limit() / 1024)
            .with_max_header_bytes(memory_limit() / 8)
            // Reads archives that are cut short, as far as they go.
            .with_member_error_handler(&|_, _| Ok(ExtractionErrorAction::Continue));
        let (volumes, size) = volumes(&parts, options)?;
        let targets = old_links(&volumes, options)?;
        Ok((volumes, size, targets))
    })?;
    let members = rars::volume_members(&volumes).map_err(real_problem)?;
    let encoding = rars::detect_volume_legacy_name_encoding(&volumes);
    let mut list = List::new();
    let mut files = Vec::new();
    // By name, the number of its member and its entry.
    let mut by_name = HashMap::new();
    for (number, member) in members.iter().enumerate() {
        go_on(progress)?;
        let name = member.decoded_name(encoding).map_err(real_problem)?;
        let mut path = String::from_utf8_lossy(&name).into_owned();
        if member.meta.family != ArchiveFamily::Rar50Plus {
            path = path.replace('\\', "/");
        }
        let path = tidy(&path);
        if path.is_empty() {
            continue;
        }
        let mut source = number;
        let kind = match kind(member) {
            Kind::Folder => EntryKind::Dir,
            Kind::File => EntryKind::File { size: member.meta.unpacked_size, runs: Vec::new() },
            Kind::Link(target) => EntryKind::Link { target, is_dir: false },
            Kind::OldLink => match targets.get(&number) {
                Some(target) => EntryKind::Link { target: target.clone(), is_dir: false },
                None => {
                    list.leave_out(&path, "it is a link that needs a password or is damaged")?;
                    continue;
                }
            },
            Kind::Copy(original) => match by_name.get(&tidy(&original)) {
                Some(&(member, entry)) => {
                    source = member;
                    let original: &Entry = &list.entries[entry];
                    original.kind.clone()
                }
                None => {
                    list.leave_out(&path, NO_ORIGINAL)?;
                    continue;
                }
            },
            Kind::Unknown => {
                list.leave_out(&path, NOT_READABLE_YET)?;
                continue;
            }
        };
        let is_file = matches!(kind, EntryKind::File { .. });
        let marks = match member.meta.attr_source() {
            AttrSource::Dos => member.meta.file_attr,
            _ => 0,
        };
        let date = member.times().ok().and_then(|times| times.modified);
        let date = date.and_then(|date| i64::try_from(date.unix_nanoseconds()).ok());
        let entry = list.add(Entry {
            path: path.clone(),
            kind,
            modified_ns: date.unwrap_or(NO_DATE),
            readonly: marks & 1 != 0,
            hidden: marks & 2 != 0,
        })?;
        if is_file {
            files.push((source, entry));
            by_name.insert(path, (source, entry));
        }
    }
    list.find_link_types();
    for cut in volumes.iter().filter_map(Archive::truncation).filter(|cut| !cut.members_complete) {
        if let TruncatedBlock::Member(name) = &cut.block
            && let Ok(name) = decoded_name(name, str::from_utf8(name).is_ok(), encoding)
            && !name.is_empty()
        {
            let name = String::from_utf8_lossy(&name).replace('\\', "/");
            list.leave_out(&tidy(&name), TOO_SHORT)?;
        }
        list.leave_out(parts.name(), CUT)?;
    }
    let needs_password = |&(member, _): &(usize, usize)| members[member].meta.is_encrypted;
    let locked = files.iter().any(needs_password);
    let known_password = OnceLock::new();
    if let Some(password) = password.filter(|_| volumes.iter().any(Archive::has_encrypted_headers))
    {
        _ = known_password.set(password.clone());
    }
    let details = members.iter().map(Details::of).collect();
    let is_solid = volumes.iter().any(Archive::is_solid);
    let reader = Box::new(RarReader { volumes, is_solid, details, files, known_password });
    Ok(Opened { size: Some(size), entries: list.entries, left_out: list.left_out, locked, reader })
}

enum Kind {
    File,
    Folder,
    /// Where it leads to is in its header.
    Link(String),
    /// Where it leads to is its content.
    OldLink,
    /// Has the content of the file with this name.
    Copy(String),
    Unknown,
}

fn kind(member: &ArchiveMember) -> Kind {
    let meta = &member.meta;
    if let Some(link) = member.readable_redirection() {
        let target = String::from_utf8_lossy(&link.target_name).into_owned();
        return if link.redirection_type < 4 { Kind::Link(target) } else { Kind::Copy(target) };
    }
    let is_old = meta.family != ArchiveFamily::Rar50Plus;
    let is_link = meta.attr_source() == AttrSource::Unix && meta.file_attr & 0o170_000 == 0o120_000;
    match () {
        () if meta.is_redirection => Kind::Unknown,
        () if meta.is_directory => Kind::Folder,
        () if is_old && is_link => Kind::OldLink,
        () => Kind::File,
    }
}

/// Opens all parts of an archive, no matter which one this is. Also returns their size.
fn volumes(parts: &Parts, options: ArchiveReadOptions) -> Result<(Vec<Archive>, u64)> {
    if parts.next_part().is_some() {
        // It was cut by a program that knows nothing about its content.
        let archive = ArchiveReader::read_reader_with_options(parts.clone(), options);
        return Ok((vec![archive.map_err(real_problem)?], parts.len()));
    }
    let mut session = ReadSession::new(options);
    let mut read = |path: &Path| {
        session.read_path(path).map_err(|e| match real_problem(e) {
            Error::Io { source, .. } => Error::Io { path: path.to_owned(), source },
            e => e,
        })
    };
    let path = parts.path();
    let is_program = parts.origin().is_program;
    let find_first = || volume_name::find_first(path).filter(|_| !is_program);
    let mut first = find_first().unwrap_or_else(|| path.to_owned());
    // The library would also find marks in the program.
    let mut archive = if is_program {
        ArchiveReader::read_reader_with_options(parts.clone(), options).map_err(real_problem)?
    } else {
        read(&first)?
    };
    if !archive.is_volume() && first != path {
        // The name only looks like the name of a part.
        first = path.to_owned();
        archive = read(&first)?;
    }
    if !archive.is_volume() {
        return Ok((vec![archive], parts.len()));
    }
    let number = volume_name::parse(&first).and_then(|name| name.index);
    if archive.is_first_volume() == Some(false) || number.is_some_and(|number| number > 0) {
        let earlier = (0..number.unwrap_or(0)).filter_map(|number| part_name(&first, number));
        return Err(match { earlier }.find(|path| !path.is_file()) {
            Some(path) => Error::MissingPart(path),
            None => Error::damaged("it is a later part, and its name doesn't say of what"),
        });
    }
    let size = |path: &Path| fs::metadata(path).map_or(0, |meta| meta.len());
    let mut total = size(&first);
    let mut volumes = vec![archive];
    // Only the first part can be a program.
    let first = if is_program { first.with_extension("rar") } else { first };
    while let [start, ..] = &volumes[..]
        && let Some(last) = volumes.last()
        && last.has_next_volume() != Some(false)
        && let Some(next) = start.volume_path(&first, volumes.len())
    {
        if !next.is_file() {
            // The oldest ones don't say which part is the last.
            let is_open = last.members().last().is_some_and(|member| member.meta.is_split_after);
            if is_open || last.has_next_volume() == Some(true) {
                return Err(Error::MissingPart(next));
            }
            break;
        }
        total += size(&next);
        let next = read(&next)?;
        volumes.push(next);
    }
    Ok((volumes, total))
}

/// The name of another part of the same archive.
fn part_name(path: &Path, number: usize) -> Option<PathBuf> {
    match volume_name::part_width(path) {
        Some(width) => volume_name::part_style(path, number, width),
        None if number == 0 => Some(path.with_extension("rar")),
        None => volume_name::old_style(path, number),
    }
}

/// By member, where the links lead to that store it as their content.
fn old_links(volumes: &[Archive], options: ArchiveReadOptions) -> Result<HashMap<usize, String>> {
    /// For all of them. Nobody has this many.
    const ENOUGH: u64 = 64 << 20;
    let members = rars::volume_members(volumes).map_err(real_problem)?;
    let mut room = ENOUGH;
    let mut links = Vec::new();
    for (number, member) in members.iter().enumerate() {
        let size = member.meta.unpacked_size;
        let is_readable = !member.meta.is_encrypted || options.password.is_some();
        if matches!(kind(member), Kind::OldLink) && is_readable && size <= LONGEST_PATH.min(room) {
            room -= size;
            links.push(number);
        }
    }
    if links.is_empty() {
        return Ok(HashMap::new());
    }
    let targets = rars::read_volume_members_at_with_options(volumes, &links, options);
    let targets = targets.map_err(real_problem)?.into_iter();
    let targets = targets.map(|target| String::from_utf8(target?).ok().filter(|t| !t.is_empty()));
    Ok(links.into_iter().zip(targets).filter_map(|(link, target)| Some((link, target?))).collect())
}

/// Does something that only the library's own signal can stop.
fn cancellable<T: Send>(
    progress: &dyn Progress,
    work: impl FnOnce(&ReadCancellation) -> Result<T> + Send,
) -> Result<T> {
    let token = ReadCancellation::new();
    let (done, wait) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let token = &token;
        scope.spawn(move || _ = done.send(guarded(|| work(token))));
        loop {
            match wait.recv_timeout(BLINK) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Error::damaged(NO_SENSE)),
            }
            if go_on(progress).is_err() {
                token.cancel();
            }
        }
    })
}

/// How long a cancelled extraction may go unnoticed.
const BLINK: Duration = Duration::from_millis(50);

const NO_SENSE: &str = "its data makes no sense";

fn bytes(password: &Password) -> &[u8] {
    password.as_str().as_bytes()
}

fn real_problem(e: RarError) -> Error {
    let why = e.root_cause().to_string();
    match (e.kind(), e.root_cause()) {
        (ErrorKind::Io, RarError::Io(e)) if e.kind != io::ErrorKind::UnexpectedEof => {
            Error::from(io::Error::new(e.kind, e.message.clone()))
        }
        (ErrorKind::PasswordRequired, _) => Error::PasswordNeeded,
        (ErrorKind::BadPassword, _) => Error::WrongPassword,
        (ErrorKind::Cancelled, _) => Error::Cancelled,
        (ErrorKind::ResourceLimit, _) => Error::NotEnoughMemory,
        (ErrorKind::UnsupportedFeature | ErrorKind::UnsupportedFormat, _) => {
            Error::NotSupported(why)
        }
        _ => Error::damaged(why),
    }
}

/// Says why a file can't be extracted.
fn reason(e: &RarError) -> String {
    let why = e.root_cause();
    match (e.kind(), why) {
        (_, RarError::WrongMemberPassword) => DIFFERENT_PASSWORD.into(),
        // The older ones can't tell.
        (ErrorKind::BadPassword, _) | (_, RarError::CorruptEncryptedData) => {
            "it is damaged or has a different password".into()
        }
        (ErrorKind::ResourceLimit, _) => TOO_BIG.into(),
        (ErrorKind::UnsupportedFeature | ErrorKind::UnsupportedFormat, _) => {
            format!("it is compressed in a way zipit can't read ({why})")
        }
        _ => format!("it is damaged: {why}"),
    }
}

/// What extracting has to know about a member.
#[derive(Clone, Copy)]
struct Details {
    size: u64,
    is_encrypted: bool,
    /// How much memory its dictionary takes.
    dictionary: u64,
}

impl Details {
    fn of(member: &ArchiveMember) -> Self {
        let dictionary = match member.detail {
            _ if member.meta.is_stored => 0,
            ArchiveMemberDetail::Rar50Plus { compression_info, .. } => dictionary(compression_info),
            _ => 4 << 20,
        };
        let meta = &member.meta;
        Self { size: meta.unpacked_size, is_encrypted: meta.is_encrypted, dictionary }
    }
}

/// The dictionary that a file's settings ask for.
fn dictionary(settings: u64) -> u64 {
    let bits = |at: u32| settings >> at & 0x1f;
    match settings & 0x3f {
        0 => (128 << 10) << bits(10).min(15),
        _ => (32 + bits(15)) << (12 + bits(10)),
    }
}

struct RarReader {
    volumes: Vec<Archive>,
    /// Whether files can only be read after those before them.
    is_solid: bool,
    /// By member.
    details: Vec<Details>,
    /// The number of a member, and an entry that gets its data. A member can have several.
    files: Vec<(usize, usize)>,
    /// One that opened the names, so it is right.
    known_password: OnceLock<Password>,
}

/// By member, the entries that get its data.
type Wanted = BTreeMap<usize, Vec<usize>>;

impl Reader for RarReader {
    fn check(&self, password: &Password) -> Result<()> {
        if self.known_password.get().is_some_and(|known| known.as_str() == password.as_str()) {
            return Ok(());
        }
        let options = ArchiveReadOptions::with_password(bytes(password));
        let verdict = fits_any_member(&self.volumes, bytes(password), options);
        let opens = match verdict.map_err(real_problem)? {
            PasswordVerdict::Correct => true,
            PasswordVerdict::Wrong => false,
            // The older ones can't tell without extracting something.
            PasswordVerdict::Undetermined => self.opens_any(options)?,
        };
        if opens { Ok(()) } else { Err(Error::WrongPassword) }
    }

    fn read(&self, wanted: &[usize], run: &Run) -> Result<()> {
        let wanted: HashSet<_> = wanted.iter().collect();
        let mut files = Wanted::new();
        for (member, entry) in self.files.iter().filter(|(_, entry)| wanted.contains(entry)) {
            files.entry(*member).or_default().push(*entry);
        }
        let dictionary = files.keys().map(|&member| self.details[member].dictionary).max();
        let memory = dictionary.unwrap_or(0).saturating_add(OTHER_MEMORY);
        let at_once = if self.is_solid { 1 } else { (run.memory_limit / memory).max(1) };
        let at_once = usize::try_from(at_once).unwrap_or(usize::MAX).min(run.threads);
        let files: Vec<_> = files.into_iter().collect();
        let sizes: Vec<_> = files.iter().map(|&(member, _)| self.details[member].size).collect();
        let shares = share_out(&sizes, at_once);
        in_parallel(
            shares.len(),
            &shares,
            || (),
            |(), share| {
                let files = share.items.iter().map(|&item| files[item].clone()).collect();
                self.read_some(&files, share.threads(run.threads, &sizes), run)
            },
        )
    }
}

/// What the library needs for each file that is extracted, besides the dictionary.
const OTHER_MEMORY: u64 = 32 << 20;

/// Some of the files, for one thread.
#[derive(Debug, Default, PartialEq)]
struct Share {
    items: Vec<usize>,
    work: u64,
}

/// Small files are work, too.
fn work(size: u64) -> u64 {
    size.saturating_add(100_000)
}

/// Gives each file to whoever has the least to do.
fn share_out(sizes: &[u64], count: usize) -> Vec<Share> {
    let mut shares: Vec<_> = (0..count.min(sizes.len())).map(|_| Share::default()).collect();
    for (item, &size) in sizes.iter().enumerate() {
        let Some(share) = shares.iter_mut().min_by_key(|share| share.work) else { break };
        share.items.push(item);
        share.work = share.work.saturating_add(work(size));
    }
    shares
}

impl Share {
    /// A single large file can use many threads.
    fn threads(&self, threads: usize, sizes: &[u64]) -> usize {
        let total: u128 = sizes.iter().map(|&size| u128::from(work(size))).sum();
        let part = threads as u128 * u128::from(self.work) / total.max(1);
        usize::try_from(part).unwrap_or(1).clamp(1, threads.max(1))
    }
}

/// What comes through the queue.
enum Message {
    /// The next pieces are this member's.
    Start(usize),
    Piece(Vec<u8>),
    /// It was complete and its checksum is right.
    End,
    /// The rest can't be read, and why.
    Failed(String),
}

impl RarReader {
    fn read_some(&self, files: &Wanted, threads: usize, run: &Run) -> Result<()> {
        let token = ReadCancellation::new();
        let (queue, messages) = mpsc::sync_channel(4);
        let result = thread::scope(|scope| {
            let options = ArchiveReadOptions::with_optional_password(run.password.map(bytes))
                .with_cancellation(&token)
                .with_threads(threads)
                .with_max_rar50_dictionary_bytes(run.memory_limit);
            let library = scope.spawn(move || self.extract(files, options, queue));
            let mut data = Data { messages, run, piece: Vec::new(), used: 0, is_open: false };
            let result = data.deliver_all(files);
            if result.is_err() {
                token.cancel();
            }
            // Without it, nothing waits for a place in the queue any more.
            drop(data);
            let library = library.join().unwrap_or_else(|_| Err(Error::damaged(NO_SENSE)));
            result.and(library)
        });
        let entries: Vec<_> = files.values().flatten().copied().collect();
        match result {
            Err(Error::Damaged(why)) => run.fail(&entries, &format!("it is damaged: {why}")),
            Err(Error::NotEnoughMemory) => run.fail(&entries, TOO_BIG),
            Err(Error::NotSupported(why)) => {
                run.fail(&entries, &format!("it is compressed in a way zipit can't read ({why})"))
            }
            result => result,
        }
    }

    /// Sends the content of these members.
    fn extract(
        &self,
        files: &Wanted,
        options: ArchiveReadOptions,
        queue: SyncSender<Message>,
    ) -> Result<()> {
        let failed = |_: &ArchiveMember, e: &RarError| {
            if matches!(real_problem(e.clone()), Error::Io { .. } | Error::Cancelled) {
                return Ok(ExtractionErrorAction::Abort);
            }
            queue.send(Message::Failed(reason(e))).map_err(|_| RarError::Cancelled)?;
            Ok(ExtractionErrorAction::Continue)
        };
        let mut open = |member: usize, _: &_| {
            queue.send(Message::Start(member)).map_err(|_| RarError::Cancelled)?;
            let piece = Vec::with_capacity(PIECE / 4);
            Ok(Box::new(Sender { queue: queue.clone(), piece }) as Box<dyn Write>)
        };
        self.walk(files.keys().copied(), options.with_member_error_handler(&failed), &mut open)
            .map_err(real_problem)
    }

    fn walk(
        &self,
        members: impl Iterator<Item = usize>,
        options: ArchiveReadOptions,
        open: &mut rars::extract_engine::OpenMember,
    ) -> RarResult<()> {
        let volumes = VolumeSet::Opened(&self.volumes);
        walk_selected_volumes(volumes, options, &members.collect(), open, &mut |_, _| Ok(()))
    }

    /// Whether the password in the options opens some file.
    fn opens_any(&self, options: ArchiveReadOptions) -> Result<bool> {
        let details = self.details.iter().enumerate();
        let mut locked: Vec<_> = details
            .filter(|(_, details)| details.is_encrypted && details.size > 0)
            .map(|(member, details)| (details.size, member))
            .collect();
        if !self.is_solid {
            locked.sort_unstable();
        }
        // Another one may tell if the first is damaged or has a different password.
        for (_, member) in locked.into_iter().take(if self.is_solid { 1 } else { 3 }) {
            let had_enough = Arc::new(AtomicBool::new(false));
            let mut open = |_: usize, _: &_| {
                let sample = Sample { left: 16 << 20, had_enough: had_enough.clone() };
                Ok(Box::new(sample) as Box<dyn Write>)
            };
            let result = guarded(|| {
                self.walk([member].into_iter(), options, &mut open).map_err(real_problem)
            });
            match result {
                _ if had_enough.load(Ordering::Relaxed) => return Ok(true),
                // As far as anyone can tell, it is right.
                Ok(()) | Err(Error::NotSupported(_) | Error::NotEnoughMemory) => return Ok(true),
                Err(e @ Error::Io { .. }) => return Err(e),
                Err(_) => {}
            }
        }
        Ok(false)
    }
}

/// Takes so much and no more.
struct Sample {
    left: usize,
    had_enough: Arc<AtomicBool>,
}

impl Write for Sample {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.left {
            self.had_enough.store(true, Ordering::Relaxed);
            return Err(io::Error::other("enough"));
        }
        self.left -= data.len();
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The library's end of the queue.
struct Sender {
    queue: SyncSender<Message>,
    piece: Vec<u8>,
}

impl Sender {
    fn send(&self, message: Message) -> io::Result<()> {
        self.queue.send(message).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Write for Sender {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let len = data.len().min(self.piece.capacity() - self.piece.len());
        self.piece.extend_from_slice(&data[..len]);
        if self.piece.len() == self.piece.capacity() {
            let next = Vec::with_capacity(self.piece.capacity());
            let piece = std::mem::replace(&mut self.piece, next);
            self.send(Message::Piece(piece))?;
        }
        Ok(len)
    }

    /// The library does this once, after it has compared the checksum.
    fn flush(&mut self) -> io::Result<()> {
        let piece = std::mem::take(&mut self.piece);
        self.send(Message::Piece(piece))?;
        self.send(Message::End)
    }
}

/// Our end of the queue. Reads one member after the other.
struct Data<'a> {
    messages: Receiver<Message>,
    run: &'a Run<'a>,
    piece: Vec<u8>,
    used: usize,
    /// Whether more of this member may come.
    is_open: bool,
}

impl Data<'_> {
    fn deliver_all(&mut self, files: &Wanted) -> Result<()> {
        // Whatever else comes is the rest of a file that turned out to be no good.
        while let Some(message) = self.next()? {
            if let Message::Start(member) = message {
                (self.piece, self.used, self.is_open) = (Vec::new(), 0, true);
                self.run.deliver(files.get(&member).map_or(&[], Vec::as_slice), self)?;
            }
        }
        Ok(())
    }

    /// Returns nothing once the library is done.
    fn next(&mut self) -> Result<Option<Message>> {
        loop {
            match self.messages.recv_timeout(BLINK) {
                Ok(message) => return Ok(Some(message)),
                Err(RecvTimeoutError::Timeout) => go_on(self.run.progress)?,
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }
}

impl Read for Data<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.used == self.piece.len() && self.is_open {
            match self.next().map_err(io::Error::other)? {
                Some(Message::Piece(piece)) => (self.piece, self.used) = (piece, 0),
                Some(Message::End) => self.is_open = false,
                Some(Message::Failed(why)) => {
                    self.is_open = false;
                    return Err(io::Error::other(Error::Damaged(why)));
                }
                // What stopped it is known only at the very end.
                Some(Message::Start(_)) | None => {
                    self.is_open = false;
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
        let rest = &self.piece[self.used..];
        let len = rest.len().min(out.len());
        out[..len].copy_from_slice(&rest[..len]);
        self.used += len;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_shared_out_evenly() {
        let of = |sizes: &[u64], count| {
            let shares = share_out(sizes, count);
            let threads: Vec<_> = shares.iter().map(|share| share.threads(8, sizes)).collect();
            (shares.into_iter().map(|share| share.items).collect::<Vec<_>>(), threads)
        };
        assert_eq!(of(&[5; 5], 2), (vec![vec![0, 2, 4], vec![1, 3]], vec![4, 3]));
        assert_eq!(of(&[], 8), (vec![], vec![]));
        assert_eq!(of(&[5], 8), (vec![vec![0]], vec![8]));
        // The large one gets nearly all threads, and no other files.
        let (items, threads) = of(&[10, 900 << 20, 10, 10], 3);
        assert_eq!((items, threads), (vec![vec![0, 3], vec![1], vec![2]], vec![1, 7, 1]));
        assert_eq!(of(&[u64::MAX, u64::MAX, 0], 2).1, [3, 3]);
    }

    #[test]
    fn dictionaries() {
        let settings = |version: u64, power: u64, fraction: u64| {
            version | 3 << 7 | power << 10 | fraction << 15
        };
        assert_eq!(dictionary(settings(0, 0, 0)), 128 << 10);
        assert_eq!(dictionary(settings(0, 8, 0)), 32 << 20);
        assert_eq!(dictionary(settings(1, 8, 0)), 32 << 20);
        assert_eq!(dictionary(settings(1, 15, 16)), 6 << 30);
        // The most that fits into the settings.
        assert_eq!(dictionary(u64::MAX), 63 << 43);
    }
}

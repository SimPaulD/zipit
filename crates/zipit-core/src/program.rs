//! A self-extracting archive is a small program with a `.zipit` right behind it.

use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::format::MAGIC;
use crate::other::Kind;
use crate::{Error, Result};

/// The program that belongs in front of an archive. It is installed beside this one.
pub fn starter() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("zipit-sfx.exe"))
}

/// Where the `.zipit` in this file starts, if there is one: at the start, or behind a program.
/// Like `program_end`, this goes back to the start of the file.
pub(crate) fn archive_start(file: &File) -> io::Result<Option<u64>> {
    let start = find_archive(file);
    // Windows also moves there when it reads at some place.
    (&*file).rewind()?;
    start
}

fn find_archive(file: &File) -> io::Result<Option<u64>> {
    let is_archive_at = |at| Ok::<_, io::Error>(read(file, at)? == Some(MAGIC));
    if is_archive_at(0)? {
        return Ok(Some(0));
    }
    match find_end(file)? {
        Some(end) if is_archive_at(end)? => Ok(Some(end)),
        _ => Ok(None),
    }
}

/// What another program's self-extracting archive holds, and where that starts.
///
/// It is behind the program, so marks in the program itself mean nothing. What is there also has
/// to make sense, because installers have all kinds of data behind them.
pub(crate) fn find_other(file: &File) -> io::Result<Option<(Kind, u64)>> {
    let found = find_behind(file);
    (&*file).rewind()?;
    found
}

fn find_behind(file: &File) -> io::Result<Option<(Kind, u64)>> {
    /// How much there can be in between, such as the settings of an installer.
    const FURTHEST: u64 = 4 << 20;
    let end = match find_end(file)? {
        Some(end) => end,
        None => match dos_end(file)? {
            Some(end) => end,
            None => return Ok(None),
        },
    };
    let len = file.metadata()?.len();
    let zip = find_zip(file, end, len)?.filter(|zip| zip.first - end <= FURTHEST);
    // An archive that isn't compressed can have others in it, so the first one counts.
    let last = zip.as_ref().map_or(len, |zip| zip.first).min(end + FURTHEST);
    let data = read_some(file, end, (last + 64).min(len).saturating_sub(end))?;
    let marks = data.iter().enumerate().filter(|&(_, byte)| matches!(byte, b'7' | b'R'));
    let kinds = marks.filter_map(|(at, _)| Some((kind_of(&data[at..])?, end + at as u64)));
    let first = { kinds }.next().filter(|&(_, at)| at <= last);
    Ok(first.or(zip.map(|zip| (Kind::Zip, zip.start))))
}

/// Looks at a mark, and whether the checksum behind it is right.
fn kind_of(data: &[u8]) -> Option<Kind> {
    let number = |at: usize| {
        let bytes = data.get(at..)?.first_chunk()?;
        Some(u32::from_le_bytes(*bytes))
    };
    let sum = |from, to| data.get(from..to).map(crc32fast::hash);
    let (is_right, kind) = match data {
        [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, ..] => (sum(12, 32) == number(8), Kind::SevenZip),
        [b'R', b'a', b'r', b'!', 0x1a, 7, 0, _, _, _, _, _, len, high, ..] => {
            let len = usize::from(u16::from_le_bytes([*len, *high]));
            // Only half of it is stored.
            let stored = number(7)? as u16;
            (sum(9, 7 + len).is_some_and(|sum| sum as u16 == stored), Kind::Rar)
        }
        // Its first header is always shorter than 128 bytes, so its length is a single one.
        [b'R', b'a', b'r', b'!', 0x1a, 7, 1, 0, _, _, _, _, len @ ..=0x7f, ..] => {
            (sum(12, 13 + usize::from(*len)) == number(8), Kind::Rar)
        }
        _ => return None,
    };
    is_right.then_some(kind)
}

struct FoundZip {
    /// Where to read from. The list of a `.zip` says where the files are, and some programs
    /// count from the start of the program.
    start: u64,
    /// Where its first file is.
    first: u64,
}

/// A `.zip` has its list at its end.
fn find_zip(file: &File, end: u64, len: u64) -> io::Result<Option<FoundZip>> {
    /// Its own end with the longest comment, and a signature.
    const FURTHEST: u64 = 22 + 0xffff + 100;
    let from = len.saturating_sub(FURTHEST).max(end);
    let tail = read_some(file, from, len.saturating_sub(from))?;
    let Some(at) = tail.windows(22).rposition(|end| end.starts_with(b"PK\x05\x06")) else {
        return Ok(None);
    };
    let short =
        |at: usize| tail[at..].first_chunk().map_or(0, |n| u64::from(u32::from_le_bytes(*n)));
    let long = |at: usize| tail[at..].first_chunk().map_or(0, |n| u64::from_le_bytes(*n));
    let (mut size, mut list, mut list_end) = (short(at + 12), short(at + 16), from + at as u64);
    // Large ones have two more records before it.
    if let Some(big) = at.checked_sub(20 + 56)
        && tail[big..].starts_with(b"PK\x06\x06")
    {
        (size, list, list_end) = (long(big + 40), long(big + 48), from + big as u64);
    }
    // Where the list is, and where that should be.
    let Some(start) = list_end.checked_sub(size).and_then(|at| at.checked_sub(list)) else {
        return Ok(None);
    };
    let Some(line) = read::<46>(file, start + list)? else { return Ok(None) };
    let first = start + u64::from(u32::from_le_bytes([line[42], line[43], line[44], line[45]]));
    let is_zip = line.starts_with(b"PK\x01\x02")
        && first >= end
        && read(file, first)? == Some(*b"PK\x03\x04");
    Ok(is_zip.then_some(FoundZip { start, first }))
}

/// How long a program for MS-DOS is. It says so in blocks of 512 bytes.
fn dos_end(file: &File) -> io::Result<Option<u64>> {
    Ok(match read(file, 0)? {
        Some([b'M', b'Z', last, last_high, blocks, high]) => {
            let blocks = u64::from(u16::from_le_bytes([blocks, high]));
            match u64::from(u16::from_le_bytes([last, last_high])) {
                0 => Some(blocks * 512),
                last => (blocks * 512).checked_sub(512).map(|len| len + last),
            }
        }
        _ => None,
    })
}

/// Up to `len` bytes, or less if the file ends before.
fn read_some(file: &File, at: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len as usize];
    let mut done = 0;
    while done < bytes.len() {
        match file.seek_read(&mut bytes[done..], at + done as u64)? {
            0 => break,
            n => done += n,
        }
    }
    bytes.truncate(done);
    Ok(bytes)
}

/// The program at `path`, ready for an archive behind it. A signature is left out, because it
/// is behind the program too and wouldn't be valid any more.
pub(crate) fn read_program(path: &Path) -> Result<Vec<u8>> {
    let io_error = |source| Error::Io { path: path.to_path_buf(), source };
    let wrong = || io_error(io::Error::other("this is not the right program"));
    let mut file = File::open(path).map_err(io_error)?;
    let end = program_end(&file).map_err(io_error)?.ok_or_else(wrong)?;
    let mut program = Vec::new();
    file.read_to_end(&mut program).map_err(io_error)?;
    program.truncate(end as usize);
    // Where the signature was, in a program for 64 bits.
    let header = program.get(0x3c..0x40).map(|at| u32::from_le_bytes([at[0], at[1], at[2], at[3]]));
    let entry = header.ok_or_else(wrong)? as usize + 24 + 112 + 4 * 8;
    program.get_mut(entry..entry + 8).ok_or_else(wrong)?.fill(0);
    Ok(program)
}

/// How long a Windows program is, without what was added behind it.
pub(crate) fn program_end(file: &File) -> io::Result<Option<u64>> {
    let end = find_end(file);
    (&*file).rewind()?;
    end
}

fn find_end(file: &File) -> io::Result<Option<u64>> {
    let number = |at| Ok::<_, io::Error>(read(file, at)?.map(u32::from_le_bytes).map(u64::from));
    if read(file, 0)? != Some(*b"MZ") {
        return Ok(None);
    }
    let Some(header) = number(0x3c)? else { return Ok(None) };
    if read(file, header)? != Some(*b"PE\0\0") {
        return Ok(None);
    }
    let short = |at| Ok::<_, io::Error>(read(file, at)?.map(u16::from_le_bytes).map(u64::from));
    let (Some(sections), Some(optional)) = (short(header + 6)?, short(header + 20)?) else {
        return Ok(None);
    };
    let mut end = 0;
    for i in 0..sections {
        let section = header + 24 + optional + 40 * i;
        let (Some(len), Some(at)) = (number(section + 16)?, number(section + 20)?) else {
            return Ok(None);
        };
        end = end.max(at + len);
    }
    Ok(Some(end))
}

/// Nothing if the file ends before.
fn read<const N: usize>(file: &File, at: u64) -> io::Result<Option<[u8; N]>> {
    let mut bytes = [0; N];
    let mut done = 0;
    while done < N {
        match file.seek_read(&mut bytes[done..], at + done as u64)? {
            0 => return Ok(None),
            n => done += n,
        }
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_program_ends_where_its_last_section_does() {
        let program = std::env::current_exe().unwrap();
        let len = fs::metadata(&program).unwrap().len();
        assert_eq!(program_end(&File::open(&program).unwrap()).unwrap(), Some(len));
    }

    /// Whatever is changed in a program, it's only not an archive.
    #[test]
    fn strange_programs_are_no_problem() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.exe");
        let start = |bytes: &[u8]| {
            fs::write(&path, bytes).unwrap();
            let file = File::open(&path).unwrap();
            assert_eq!(find_other(&file).unwrap(), None);
            archive_start(&file).unwrap()
        };
        let program = |sections: u16, optional: u16, at: u32, len: u32| {
            let mut bytes = vec![0; 0x40];
            bytes[..2].copy_from_slice(b"MZ");
            bytes[0x3c] = 0x40;
            bytes.extend(b"PE\0\0\0\0");
            bytes.extend(sections.to_le_bytes());
            bytes.extend([0; 12]);
            bytes.extend(optional.to_le_bytes());
            bytes.extend([0; 2]);
            bytes.extend([0; 16]);
            bytes.extend(len.to_le_bytes());
            bytes.extend(at.to_le_bytes());
            bytes.extend([0; 16]);
            bytes.extend([7; 100]);
            bytes
        };
        let good = [&program(1, 0, 0x80, 100)[..], &MAGIC].concat();
        assert_eq!(good.len(), 0x80 + 100 + MAGIC.len());
        assert_eq!(start(&good), Some(0x80 + 100));
        assert_eq!(start(&good[..good.len() - 1]), None);
        for strange in [
            program(0, 0, 0x80, 100),
            program(u16::MAX, u16::MAX, 0x80, 100),
            program(1, 0, u32::MAX, u32::MAX),
            b"MZ".to_vec(),
            b"M".to_vec(),
            [&[0; 0x3c][..], &[0xff; 4]].concat(),
        ] {
            assert_eq!(start(&[&strange[..], &MAGIC].concat()), None);
        }
        let mut far = good.clone();
        far[0x3c..0x40].copy_from_slice(&[0xff; 4]);
        assert_eq!(start(&far), None);
    }
}

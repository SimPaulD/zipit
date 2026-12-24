//! A self-extracting archive is a small program with a `.zipit` right behind it.

use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::format::MAGIC;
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
            archive_start(&File::open(&path).unwrap()).unwrap()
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

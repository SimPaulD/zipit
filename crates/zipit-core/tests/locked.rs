//! `.zipit` files with a password.

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use rayon::prelude::*;
use zipit_core::{
    Archive, Error, ExtractOptions, Mode, PackOptions, Password, Result, extract, pack,
    test_archive,
};
use zipit_testkit::{compare_trees, noise, sample_tree};

const PASSWORD: &str = "pä55 ț🔑";
/// The header and the settings for the password.
const START: usize = 48;
const FOOTER: usize = 48;

fn password(text: &str) -> Password {
    Password::new(text.into())
}

fn pack_locked(input: &Path, out: &Path, mode: Mode) {
    let opts = PackOptions { password: Some(password(PASSWORD)), ..PackOptions::new(mode) };
    assert!(pack(&[input.to_path_buf()], out, &opts, &()).unwrap().skipped.is_empty());
}

fn open(archive: &Path, text: &str) -> Result<Archive> {
    Archive::open_with(archive, Some(&password(text)), &())
}

/// A small archive, and the bytes of the file in it that doesn't compress.
fn locked_bytes(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    tiny_tree(&dir.join("src"));
    pack_locked(&dir.join("src"), &dir.join("a.zipit"), Mode::Fast);
    (fs::read(dir.join("a.zipit")).unwrap(), fs::read(dir.join("src/sub/b.bin")).unwrap())
}

/// Opens an archive with these bytes.
fn open_bytes(bytes: &[u8], text: &str) -> Result<Archive> {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("b.zipit"), bytes).unwrap();
    open(&dir.path().join("b.zipit"), text)
}

/// Makes the checksum fit again, as an attacker would.
fn with_checksum(mut bytes: Vec<u8>) -> Vec<u8> {
    let footer = bytes.len() - FOOTER;
    let index = u64::from_le_bytes(bytes[footer..footer + 8].try_into().unwrap()) as usize;
    let checked = [&bytes[..START], &bytes[index..footer]].concat();
    bytes[footer + 24..footer + 40].copy_from_slice(&blake3::hash(&checked).as_bytes()[..16]);
    bytes
}

#[test]
fn a_locked_archive_gives_everything_back() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    sample_tree(&src);
    for mode in [Mode::Fast, Mode::Balanced, Mode::Max] {
        let out = dir.path().join(format!("{mode:?}.zipit"));
        let dest = dir.path().join(format!("{mode:?}"));
        pack_locked(&src, &out, mode);
        let archive = open(&out, PASSWORD).unwrap();
        assert!(!archive.locked());
        assert_eq!(test_archive(&archive, &()).unwrap(), []);
        let report = extract(&archive, &dest, &ExtractOptions::default(), &()).unwrap();
        assert_eq!(report.skipped, []);
        assert_eq!(compare_trees(&src, &dest), Ok(()), "{mode:?}");
    }
}

#[test]
fn only_the_right_password_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    locked_bytes(dir.path());
    let path = dir.path().join("a.zipit");
    assert!(matches!(Archive::open(&path), Err(Error::PasswordNeeded)));
    for wrong in ["", "pä55", "pä55 ț🔑 ", "PÄ55 Ț🔑"] {
        assert!(matches!(open(&path, wrong), Err(Error::WrongPassword)), "{wrong}");
    }
}

/// Also without the password, so nobody is told that a right password is wrong.
#[test]
fn damage_is_never_taken_for_a_wrong_password() {
    let dir = tempfile::tempdir().unwrap();
    let (good, _) = locked_bytes(dir.path());
    let index = good.len() - FOOTER;
    let index = u64::from_le_bytes(good[index..index + 8].try_into().unwrap()) as usize;
    // The magic number and the version have their own messages.
    (10..START).chain(index..good.len()).collect::<Vec<_>>().par_iter().for_each(|&at| {
        let mut bytes = good.clone();
        bytes[at] ^= 0x10;
        let result = open_bytes(&bytes, PASSWORD).map(|_| ());
        let is_flag = (10..16).contains(&at);
        match result {
            Err(Error::Damaged(_)) => {}
            Err(Error::NewerVersion) if is_flag => {}
            other => panic!("byte {at}: {other:?}"),
        }
    });
    // Without its mark, it isn't read as an archive without a password.
    let mut bytes = good.clone();
    bytes[10] = 0;
    assert!(matches!(open_bytes(&bytes, PASSWORD), Err(Error::Damaged(_))));
    for len in (16..good.len()).step_by(20_011).chain(START - 1..START + 2) {
        let result = open_bytes(&good[..len], PASSWORD).map(|_| ());
        assert!(matches!(result, Err(Error::Damaged(_))), "cut to {len}: {result:?}");
    }
}

#[test]
fn changed_data_is_never_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let (good, _) = locked_bytes(dir.path());
    let index = good.len() - FOOTER;
    let index = u64::from_le_bytes(good[index..index + 8].try_into().unwrap()) as usize;
    for at in [START, START + 1, 1000, 200_000, index - 17, index - 1] {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        let archive = open_bytes(&bytes, PASSWORD).unwrap();
        assert!(!test_archive(&archive, &()).unwrap().is_empty(), "byte {at}");
    }
}

#[test]
fn nothing_can_be_read_without_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, content) = locked_bytes(dir.path());
    let pieces: HashSet<&[u8]> =
        content.as_chunks::<16>().0.iter().map(|piece| &piece[..]).collect();
    assert!(!bytes.windows(16).any(|piece| pieces.contains(piece)));
    for name in ["a.txt", "b.bin", "sub/", "hello", "more text", PASSWORD, "pä55"] {
        assert!(!bytes.windows(name.len()).any(|piece| piece == name.as_bytes()), "{name}");
    }
    // The size of the hidden list isn't told either.
    let footer = bytes.len() - FOOTER;
    assert_eq!(bytes[footer + 16..footer + 24], [0; 8]);
}

/// Otherwise somebody could see that two archives hold the same, or compare them to find
/// out what changed.
#[test]
fn the_same_files_give_another_archive_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let (one, _) = locked_bytes(dir.path());
    pack_locked(&dir.path().join("src"), &dir.path().join("b.zipit"), Mode::Fast);
    let two = fs::read(dir.path().join("b.zipit")).unwrap();
    assert_eq!(one.len(), two.len());
    let same = one.iter().zip(&two).skip(START).filter(|(a, b)| a == b).count();
    assert!(same < one.len() / 100, "{same} of {}", one.len());
}

#[test]
fn settings_that_would_stop_the_computer_are_refused_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (good, _) = locked_bytes(dir.path());
    let with = |at: usize, value: u32| {
        let mut bytes = good.clone();
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let start = Instant::now();
        let error = open_bytes(&with_checksum(bytes), PASSWORD).err().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2), "{at}: {value}");
        error
    };
    let (memory, passes, lanes, reserved) = (32, 36, 40, 44);
    for value in [2 << 20, u32::MAX] {
        assert!(matches!(with(memory, value), Error::NotEnoughMemory));
    }
    for (at, value) in [(memory, 0), (memory, 31), (passes, 0), (passes, 17), (passes, u32::MAX)] {
        assert!(matches!(with(at, value), Error::Damaged(_)), "{at}: {value}");
    }
    for value in [0, 17, u32::MAX] {
        assert!(matches!(with(lanes, value), Error::Damaged(_)), "{value}");
    }
    assert!(matches!(with(reserved, 1), Error::NewerVersion));
    // With another salt, it is another key.
    assert!(matches!(with(16, 0), Error::WrongPassword));
}

/// Blocks are encrypted on several cores; each must still get its own number.
#[test]
fn many_blocks_stay_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("large"), noise("large", 60_000_000)).unwrap();
    pack_locked(&src, &dir.path().join("a.zipit"), Mode::Fast);
    let archive = open(&dir.path().join("a.zipit"), PASSWORD).unwrap();
    assert_eq!(test_archive(&archive, &()).unwrap(), []);
}

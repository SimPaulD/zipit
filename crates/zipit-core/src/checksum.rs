//! Checksums of a file, to compare it with what its publisher says.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::Arc;
use std::{io, thread};

use crossbeam_channel::{Receiver, bounded};
use sha2::Digest;

use crate::{Error, MIB, Progress, Result, go_on};

/// Checksums of one file, all in lower case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checksums {
    pub sha256: String,
    pub sha1: String,
    pub md5: String,
    pub sha512: String,
    pub crc32: String,
    pub blake3: String,
}

/// What came of comparing a file with a published checksum. The text is the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Same(&'static str),
    Different(&'static str),
    NotAChecksum,
}

impl Match {
    /// Whether nobody can make another file with the same checksum on purpose.
    pub fn is_safe(kind: &str) -> bool {
        !matches!(kind, "SHA-1" | "MD5" | "CRC-32")
    }
}

/// Reads the file once for all of them.
pub fn checksums(path: &Path, progress: &dyn Progress) -> Result<Checksums> {
    let failed = |source: io::Error| Error::Io { path: path.to_path_buf(), source };
    if path.is_dir() {
        let why = "Only files have checksums, not folders";
        return Err(failed(io::Error::new(ErrorKind::IsADirectory, why)));
    }
    let mut file = File::open(path).map_err(failed)?;
    let total = file.metadata().map_err(failed)?.len();
    thread::scope(|scope| {
        let mut senders = Vec::new();
        let mut start = |work: fn(Receiver<Chunk>) -> String| {
            let (tx, rx) = bounded(4);
            senders.push(tx);
            scope.spawn(move || work(rx))
        };
        let threads = [
            start(digest::<sha2::Sha256>),
            start(digest::<sha1::Sha1>),
            start(digest::<md5::Md5>),
            start(digest::<sha2::Sha512>),
            start(crc32),
            start(blake3),
        ];
        let mut done = 0;
        // If this fails, the threads end because `senders` is gone.
        loop {
            go_on(progress)?;
            let mut chunk = Vec::with_capacity(MIB);
            let read = (&mut file).take(MIB as u64).read_to_end(&mut chunk).map_err(failed)?;
            if read == 0 {
                break;
            }
            let chunk = Arc::new(chunk);
            for sender in &senders {
                // Fails only if that thread has panicked, which is noticed below.
                let _ = sender.send(chunk.clone());
            }
            done += read as u64;
            progress.update(done, total.max(done), 0);
        }
        drop(senders);
        let [sha256, sha1, md5, sha512, crc32, blake3] = threads
            .map(|thread| thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        Ok(Checksums { sha256, sha1, md5, sha512, crc32, blake3 })
    })
}

type Chunk = Arc<Vec<u8>>;

fn digest<D: Digest>(chunks: Receiver<Chunk>) -> String {
    let mut state = D::new();
    chunks.iter().for_each(|chunk| state.update(&**chunk));
    state.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn crc32(chunks: Receiver<Chunk>) -> String {
    let mut state = crc32fast::Hasher::new();
    chunks.iter().for_each(|chunk| state.update(&chunk));
    format!("{:08x}", state.finalize())
}

fn blake3(chunks: Receiver<Chunk>) -> String {
    let mut state = blake3::Hasher::new();
    chunks.iter().for_each(|chunk| {
        state.update(&chunk);
    });
    state.finalize().to_hex().to_string()
}

impl Checksums {
    /// All kinds with their names, the most useful first.
    pub fn all(&self) -> [(&'static str, &str); 6] {
        [
            ("SHA-256", &self.sha256),
            ("SHA-1", &self.sha1),
            ("MD5", &self.md5),
            ("SHA-512", &self.sha512),
            ("CRC-32", &self.crc32),
            ("BLAKE3", &self.blake3),
        ]
    }

    /// Compares them with a checksum as it is found on websites and in checksum files.
    pub fn compare(&self, text: &str) -> Match {
        let (label, text) = labelled(text.trim());
        let digits = |text: &str| text.trim_start_matches("0x").replace(['-', ':'], "");
        let parts = text.split_whitespace().map(digits);
        // What comes after it is the name of the file, but that may look like more digits.
        let is_hex = |part: &String| part.bytes().all(|byte| byte.is_ascii_hexdigit());
        let mut all = String::new();
        let mut ends = Vec::new();
        for part in parts.take_while(is_hex) {
            all += &part.to_ascii_lowercase();
            ends.push(all.len());
        }
        // A CRC-32 has to stand alone: it is easy to make a file that has the start of a
        // better checksum as its CRC-32.
        ends.retain(|end| *end > 8 || *end == all.len());
        let of_length = |end: usize| {
            let kinds = self.all().into_iter();
            kinds.filter(move |(kind, sum)| sum.len() == end && label.is_none_or(|l| l == *kind))
        };
        let mut expected = None;
        for end in ends {
            for (kind, sum) in of_length(end) {
                if sum == &all[..end] {
                    return Match::Same(kind);
                }
            }
            expected = of_length(end).next().or(expected);
        }
        expected.map_or(Match::NotAChecksum, |(kind, _)| Match::Different(kind))
    }
}

/// The kind that `text` begins with, if it does, and what comes after it. There may be a
/// file name in between: `SHA256 (name) = `.
fn labelled(text: &str) -> (Option<&'static str>, &str) {
    let end = text.find(|c: char| !c.is_ascii_alphanumeric() && c != '-').unwrap_or(text.len());
    let (label, rest) = text.split_at(end);
    let kind = match &*label.replace('-', "").to_ascii_lowercase() {
        "sha256" | "sha2256" => "SHA-256",
        "sha1" => "SHA-1",
        "md5" => "MD5",
        "sha512" | "sha2512" => "SHA-512",
        "crc32" => "CRC-32",
        "blake3" => "BLAKE3",
        _ => return (None, text),
    };
    let rest = rest.trim_start();
    let rest = match rest.starts_with('(') {
        true => rest.rsplit('=').next().unwrap_or(rest),
        false => rest.trim_start_matches([':', '=']),
    };
    (Some(kind), rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::CancelAt;

    fn of(data: &[u8]) -> Checksums {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), data).unwrap();
        checksums(file.path(), &()).unwrap()
    }

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn published_examples_are_right() {
        let empty = of(b"");
        assert_eq!(
            empty.all().map(|(_, sum)| sum),
            [
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "da39a3ee5e6b4b0d3255bfef95601890afd80709",
                "d41d8cd98f00b204e9800998ecf8427e",
                "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
                 47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
                "00000000",
                "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
            ]
        );
        assert_eq!(
            of(b"abc").all().map(|(_, sum)| sum),
            [
                ABC,
                "a9993e364706816aba3e25717850c26c9cd0d89d",
                "900150983cd24fb0d6963f7d28e17f72",
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
                "352441c2",
                "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
            ]
        );
    }

    /// Longer than one part, and not a round number.
    #[test]
    fn long_files_are_read_to_the_end() {
        let data = zipit_testkit::noise("checksum", 5 * MIB + 123);
        let sums = of(&data);
        assert_eq!(sums.blake3, ::blake3::hash(&data).to_hex().as_str());
        assert_eq!(sums.crc32, format!("{:08x}", crc32fast::hash(&data)));
        let bytes = sha2::Sha512::digest(&data);
        let want: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(sums.sha512, want);
    }

    #[test]
    fn a_published_checksum_is_recognised_in_many_forms() {
        let sums = of(b"abc");
        let upper = ABC.to_uppercase();
        let groups = |n: usize, by: &str| {
            let letters: Vec<_> = upper.chars().collect();
            letters.chunks(n).map(String::from_iter).collect::<Vec<_>>().join(by)
        };
        for text in [
            ABC.to_owned(),
            format!("  {upper}\r\n"),
            groups(8, " "),
            groups(2, "-"),
            groups(32, " "),
            format!("sha256:{ABC}"),
            format!("SHA-256: {ABC}"),
            format!("{ABC}  abc.txt"),
            format!("{ABC} *my file.txt"),
            // These names look like more of it.
            format!("{ABC}  abc"),
            format!("{} abc", groups(8, " ")),
            format!("SHA256 (my file.txt) = {ABC}"),
            format!("SHA2-256(my (1) = file.txt)= {ABC}"),
            format!("SHA256          {upper}       C:\\my file.txt"),
        ] {
            assert_eq!(sums.compare(&text), Match::Same("SHA-256"), "{text:?}");
        }
        for (kind, sum) in sums.all() {
            assert_eq!(sums.compare(sum), Match::Same(kind));
            assert_eq!(sums.compare(&format!("{kind}: {sum}")), Match::Same(kind));
        }
        assert_eq!(sums.compare("0x352441C2"), Match::Same("CRC-32"));
    }

    #[test]
    fn another_checksum_is_different() {
        let (sums, other) = (of(b"abc"), of(b"abd"));
        for (kind, sum) in other.all() {
            // Nobody can see which of the two kinds it is, and SHA-256 is far more common.
            let guess = if kind == "BLAKE3" { "SHA-256" } else { kind };
            assert_eq!(sums.compare(sum), Match::Different(guess));
            assert_eq!(sums.compare(&format!("{kind}: {sum}")), Match::Different(kind));
        }
        // The right number, but of another kind than it says.
        let wrong = format!("BLAKE3: {}", sums.sha256);
        assert_eq!(sums.compare(&wrong), Match::Different("BLAKE3"));
    }

    /// Anyone can make a file with a certain CRC-32, so it must not count as a part of a
    /// better checksum.
    #[test]
    fn a_part_of_a_checksum_is_not_enough() {
        let sums = of(b"abc");
        let rest = "ffffffff ".repeat(7);
        let trap = format!("{} {rest}", sums.crc32);
        assert_eq!(sums.compare(&trap), Match::Different("SHA-256"));
        for text in ["", " ", "hello", "sha256:", &ABC[..63], &format!("{ABC}0"), "sha1: 352441c2"]
        {
            assert_eq!(sums.compare(text), Match::NotAChecksum, "{text:?}");
        }
        // Half of a group is still missing.
        assert_eq!(sums.compare(&format!("{} fffff", sums.crc32)), Match::NotAChecksum);
    }

    #[test]
    fn problems_and_cancelling() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(checksums(dir.path(), &()), Err(Error::Io { .. })));
        assert!(matches!(checksums(&dir.path().join("no"), &()), Err(Error::Io { .. })));
        let path = dir.path().join("a");
        std::fs::write(&path, vec![0; 3 * MIB]).unwrap();
        assert!(matches!(checksums(&path, &CancelAt::call(2)), Err(Error::Cancelled)));
    }
}

//! Passwords for `.zipit` files.
//!
//! Argon2id makes a key from the password and random bytes. It is slow and needs much
//! memory on purpose, so that trying many passwords takes long. With that key,
//! XChaCha20-Poly1305 encrypts every block and the index, and notices every change.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::format::{HEADER_LEN, LOCKED_START};
use crate::{Error, Password, Result, random};

/// How much longer data becomes.
pub(crate) const SEAL: usize = 16;

/// The second recommendation of RFC 9106.
const MEMORY_KB: u32 = 64 << 10;
const PASSES: u32 = 3;
const LANES: u32 = 4;

/// What an archive may ask for at most, so that opening one can't stop the computer.
const MOST_MEMORY_KB: u32 = 1 << 20;
const MOST_PASSES: u32 = 16;
const MOST_LANES: u32 = 16;

/// What the archive says about its key: random bytes, and how much work it takes.
pub(crate) struct Settings {
    salt: [u8; 16],
    memory_kb: u32,
    passes: u32,
    lanes: u32,
}

impl Settings {
    pub const LEN: usize = 32;

    pub fn new() -> Result<Self> {
        let mut salt = [0; 16];
        random(&mut salt)?;
        Ok(Self { salt, memory_kb: MEMORY_KB, passes: PASSES, lanes: LANES })
    }

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[..16].copy_from_slice(&self.salt);
        for (at, number) in [(16, self.memory_kb), (20, self.passes), (24, self.lanes)] {
            bytes[at..at + 4].copy_from_slice(&number.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Result<Self> {
        let mut salt = [0; 16];
        salt.copy_from_slice(&bytes[..16]);
        let [memory_kb, passes, lanes, reserved] = [16, 20, 24, 28]
            .map(|at| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]));
        if reserved != 0 {
            return Err(Error::NewerVersion);
        }
        if memory_kb > MOST_MEMORY_KB {
            return Err(Error::NotEnoughMemory);
        }
        if !(1..=MOST_PASSES).contains(&passes)
            || !(1..=MOST_LANES).contains(&lanes)
            || memory_kb < 8 * lanes
        {
            return Err(Error::damaged("the settings for its password are impossible"));
        }
        Ok(Self { salt, memory_kb, passes, lanes })
    }
}

/// Encrypts and decrypts the pieces of one archive. Wiped from memory when dropped.
pub(crate) struct Key {
    cipher: XChaCha20Poly1305,
    /// The header and the settings. Every piece is tied to them, so they can't be changed.
    start: [u8; LOCKED_START],
}

/// Which piece of the archive it is. A piece in another's place is noticed.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    Block(u64),
    Index,
}

impl Place {
    /// Never the same twice for one key, as each archive has its own.
    fn nonce(self) -> XNonce {
        let (kind, number) = match self {
            Self::Block(number) => (0, number),
            Self::Index => (1, 0),
        };
        let mut nonce = XNonce::default();
        nonce[0] = kind;
        nonce[16..].copy_from_slice(&number.to_le_bytes());
        nonce
    }
}

impl Key {
    pub fn new(
        password: &Password,
        settings: &Settings,
        header: [u8; HEADER_LEN as usize],
    ) -> Result<Self> {
        let failed = |e: argon2::Error| match e {
            argon2::Error::OutOfMemory => Error::NotEnoughMemory,
            e => Error::damaged(e.to_string()),
        };
        let mut key = Zeroizing::new([0; 32]);
        let params =
            Params::new(settings.memory_kb, settings.passes, settings.lanes, Some(key.len()))
                .map_err(failed)?;
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_str().as_bytes(), &settings.salt, &mut key[..])
            .map_err(failed)?;
        let mut start = [0; LOCKED_START];
        start[..header.len()].copy_from_slice(&header);
        start[header.len()..].copy_from_slice(&settings.to_bytes());
        Ok(Self { cipher: XChaCha20Poly1305::new((&*key).into()), start })
    }

    /// The archive's first bytes.
    pub fn start(&self) -> &[u8; LOCKED_START] {
        &self.start
    }

    pub fn seal(&self, place: Place, data: &mut Vec<u8>) -> Result<()> {
        self.cipher
            .encrypt_in_place(&place.nonce(), &self.start, data)
            .map_err(|_| Error::Compression("a piece can't be encrypted".to_owned()))
    }

    /// Returns whether the data is exactly what was sealed for this place. If not, it is
    /// of no use.
    #[must_use]
    pub fn open(&self, place: Place, data: &mut Vec<u8>) -> bool {
        self.cipher.decrypt_in_place(&place.nonce(), &self.start, data).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::{AssociatedData, ParamsBuilder};
    use chacha20poly1305::aead::{Aead, Payload};

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> =
            text.chars().filter_map(|c| c.to_digit(16)).map(|digit| digit as u8).collect();
        digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
    }

    /// RFC 9106, section 5.3.
    #[test]
    fn argon2id_gives_the_published_numbers() {
        let data = AssociatedData::new(&[4; 12]).unwrap();
        let params = ParamsBuilder::new().m_cost(32).t_cost(3).p_cost(4).data(data).build();
        let argon2 =
            Argon2::new_with_secret(&[3; 8], Algorithm::Argon2id, Version::V0x13, params.unwrap());
        let mut tag = [0; 32];
        argon2.unwrap().hash_password_into(&[1; 32], &[2; 16], &mut tag).unwrap();
        let want = "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659";
        assert_eq!(tag[..], hex(want));
    }

    /// draft-irtf-cfrg-xchacha, appendix A.3.1.
    #[test]
    fn xchacha20_poly1305_gives_the_published_numbers() {
        let key: Vec<u8> = (0x80..0xa0).collect();
        let nonce: Vec<u8> = (0x40..0x58).collect();
        let msg = b"Ladies and Gentlemen of the class of '99: If I could offer you only one \
            tip for the future, sunscreen would be it.";
        let cipher = XChaCha20Poly1305::new_from_slice(&key).unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let nonce: XNonce = nonce[..].try_into().unwrap();
        let sealed = cipher.encrypt(&nonce, Payload { msg, aad: &aad }).unwrap();
        let want = "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb
            731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452
            2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9
            21f9664c97637da9768812f615c68b13b52e
            c0875924c1c7987947deafd8780acf49";
        assert_eq!(sealed, hex(want));
    }

    #[test]
    fn a_piece_opens_only_where_it_belongs() {
        let mut settings = Settings::new().unwrap();
        (settings.memory_kb, settings.passes) = (32, 1);
        let password = Password::new("secret".into());
        let key = Key::new(&password, &settings, [7; 16]).unwrap();
        let other_header = Key::new(&password, &settings, [8; 16]).unwrap();
        let mut sealed = b"block".to_vec();
        key.seal(Place::Block(0), &mut sealed).unwrap();
        assert_eq!(sealed.len(), 5 + SEAL);
        let opens = |key: &Key, place| {
            let mut data = sealed.clone();
            key.open(place, &mut data).then_some(data)
        };
        assert_eq!(opens(&key, Place::Block(0)).as_deref(), Some(&b"block"[..]));
        for place in [Place::Block(1), Place::Block(1 << 32), Place::Index] {
            assert_eq!(opens(&key, place), None);
        }
        assert_eq!(opens(&other_header, Place::Block(0)), None);
    }
}

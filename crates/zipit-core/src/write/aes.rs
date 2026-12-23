//! The encryption of `.zip` files: AES-256 as WinZip defined it.

use aes::Aes256;
use aes::cipher::{Block, BlockCipherEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use zeroize::Zeroizing;

use crate::{Password, Result, random};

const BLOCK: usize = 16;
/// The definition's own number. It is why a long password matters.
const ROUNDS: u32 = 1000;

/// Encrypts one file.
pub(super) struct Lock {
    cipher: Aes256,
    mac: Hmac<Sha1>,
    counter: u128,
    /// What the last block of the key stream has left after `used` bytes.
    stream: Block<Aes256>,
    used: usize,
}

impl Lock {
    /// Also returns what comes before the data: random bytes, and two to check a password.
    pub fn new(password: &Password) -> Result<(Self, [u8; 18])> {
        let mut start = [0; 18];
        random(&mut start[..16])?;
        let mut keys = Zeroizing::new([0; 66]);
        let password = password.as_str().as_bytes();
        pbkdf2::pbkdf2_hmac::<Sha1>(password, &start[..16], ROUNDS, &mut keys[..]);
        start[16..].copy_from_slice(&keys[64..]);
        let mut key = aes::cipher::Key::<Aes256>::default();
        key.copy_from_slice(&keys[..32]);
        let cipher = Aes256::new(&key);
        zeroize::Zeroize::zeroize(&mut key[..]);
        let mac = Hmac::<Sha1>::new_from_slice(&keys[32..64])
            .map_err(|e| crate::Error::Compression(e.to_string()))?;
        Ok((
            Self { cipher, mac, counter: 0, stream: Block::<Aes256>::default(), used: BLOCK },
            start,
        ))
    }

    pub fn encrypt(&mut self, data: &mut [u8]) {
        const AT_ONCE: usize = 64;
        let mix = |data: &mut [u8], stream: &[u8]| {
            data.iter_mut().zip(stream).for_each(|(byte, key)| *byte ^= key);
        };
        let (head, rest) = data.split_at_mut(data.len().min(BLOCK - self.used));
        mix(head, &self.stream[self.used..]);
        self.used += head.len();
        for part in rest.chunks_mut(AT_ONCE * BLOCK) {
            let mut stream = [Block::<Aes256>::default(); AT_ONCE];
            let stream = &mut stream[..part.len().div_ceil(BLOCK)];
            for block in &mut *stream {
                self.counter += 1;
                block.copy_from_slice(&self.counter.to_le_bytes());
            }
            self.cipher.encrypt_blocks(stream);
            part.chunks_mut(BLOCK).zip(&*stream).for_each(|(data, key)| mix(data, key));
            if let (Some(last), left @ 1..) = (stream.last(), part.len() % BLOCK) {
                (self.stream, self.used) = (*last, left);
            }
        }
        self.mac.update(data);
    }

    /// What comes after the data, and shows that nobody changed it.
    pub fn finish(self) -> [u8; 10] {
        let mut code = [0; 10];
        code.copy_from_slice(&self.mac.finalize().into_bytes()[..10]);
        code
    }
}

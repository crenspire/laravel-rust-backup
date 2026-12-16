//! AES-256-GCM encryption of whole backup files, in a chunked format shared with the Go package
//! `github.com/crenspire/laravel-go-backup`.
//!
//! ```text
//! header  = "CRBACKUP" | version (1 byte, 1) | chunk size (u32, big endian)
//!           | nonce prefix (7 random bytes)                             = 20 bytes
//! chunk i = AES-256-GCM(plaintext chunk i) followed by its 16-byte tag
//! ```
//!
//! Every chunk but the last holds exactly the chunk size of plaintext, and the last holds from 0
//! to the chunk size. The nonce of chunk `i` is the nonce prefix, `i` as a big-endian `u32`, and
//! `1` for the last chunk or `0` for the others; the header is each chunk's additional data. A
//! file that is truncated, reordered, or extended fails to decrypt.

use std::io::{self, BufRead, BufReader, Read, Write};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit, Nonce, Tag};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

const MAGIC: &[u8; 8] = b"CRBACKUP";
const VERSION: u8 = 1;
const PREFIX: usize = 7;
const HEADER: usize = MAGIC.len() + 1 + 4 + PREFIX;
const TAG: usize = 16;

/// The plaintext size of each encrypted chunk.
pub const CHUNK_SIZE: usize = 64 * 1024;

/// The extension that ends an encrypted backup's name.
pub const ENCRYPTED_EXTENSION: &str = ".enc";

/// A 32-byte AES-256 key.
pub type Key = [u8; 32];

/// `BACKUP_ENCRYPTION_KEY` isn't 32 bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidKey(String);

/// A file that isn't an encrypted backup, was encrypted with another key, or was changed.
#[derive(Debug, thiserror::Error)]
pub enum DecryptError {
    /// The file can't be decrypted with the key.
    #[error("the file can't be decrypted: it isn't an encrypted backup, the key is wrong, or the file was changed")]
    Invalid,
    /// Reading or writing failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Decodes a key: 32 bytes as they are, or `base64:` and the base64 of 32 bytes, like `APP_KEY`.
///
/// # Errors
///
/// Fails when the key isn't 32 bytes or isn't valid base64.
pub fn parse_key(value: &str) -> Result<Key, InvalidKey> {
    let bytes = match value.strip_prefix("base64:") {
        Some(encoded) => BASE64
            .decode(encoded)
            .map_err(|_| InvalidKey("isn't valid base64 after base64:".to_owned()))?,
        None => value.as_bytes().to_vec(),
    };
    let length = bytes.len();

    bytes.try_into().map_err(|_| {
        InvalidKey(format!(
            "is {length} bytes, but AES-256 needs 32: set it to 32 characters, or to base64: and the base64 of 32 random bytes"
        ))
    })
}

fn cipher(key: &Key) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(key).expect("a 32-byte key fits AES-256")
}

fn nonce(prefix: &[u8], counter: u32, last: bool) -> Nonce<Aes256Gcm> {
    let mut bytes = [0_u8; 12];
    bytes[..PREFIX].copy_from_slice(prefix);
    bytes[PREFIX..11].copy_from_slice(&counter.to_be_bytes());
    bytes[11] = u8::from(last);

    Nonce::<Aes256Gcm>::try_from(&bytes[..]).expect("a 12-byte nonce fits AES-GCM")
}

/// Encrypts what is written to it into the inner writer. Call [`finish`](Self::finish) to write
/// the last chunk; dropping the writer without it leaves a file that fails to decrypt.
pub struct EncryptWriter<W: Write> {
    inner: W,
    cipher: Aes256Gcm,
    header: [u8; HEADER],
    buffer: Vec<u8>,
    counter: u32,
}

impl<W: Write> EncryptWriter<W> {
    /// Writes the header to `inner` and returns the writer.
    ///
    /// # Errors
    ///
    /// Fails when no random nonce prefix is available or the header can't be written.
    pub fn new(mut inner: W, key: &Key) -> io::Result<Self> {
        let mut header = [0_u8; HEADER];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        header[MAGIC.len()] = VERSION;
        header[MAGIC.len() + 1..MAGIC.len() + 5].copy_from_slice(&(CHUNK_SIZE as u32).to_be_bytes());
        getrandom::fill(&mut header[HEADER - PREFIX..]).map_err(|error| io::Error::other(error.to_string()))?;
        inner.write_all(&header)?;

        Ok(Self {
            inner,
            cipher: cipher(key),
            header,
            buffer: Vec::with_capacity(2 * CHUNK_SIZE),
            counter: 0,
        })
    }

    fn seal(&mut self, length: usize, last: bool) -> io::Result<()> {
        if self.counter == u32::MAX {
            return Err(io::Error::other("the file is too large to encrypt"));
        }
        let mut chunk = self.buffer[..length].to_vec();
        let tag = self
            .cipher
            .encrypt_inout_detached(
                &nonce(&self.header[HEADER - PREFIX..], self.counter, last),
                &self.header,
                chunk.as_mut_slice().into(),
            )
            .map_err(|_| io::Error::other("the chunk can't be encrypted"))?;
        self.counter += 1;
        self.inner.write_all(&chunk)?;
        self.inner.write_all(&tag)?;
        self.buffer.drain(..length);

        Ok(())
    }

    /// Writes the last chunk, flushes, and returns the inner writer.
    ///
    /// # Errors
    ///
    /// Fails when the inner writer fails.
    pub fn finish(mut self) -> io::Result<W> {
        self.seal(self.buffer.len(), true)?;
        self.inner.flush()?;

        Ok(self.inner)
    }
}

impl<W: Write> Write for EncryptWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        // Hold back a full chunk: only `finish` knows which chunk is the last.
        while self.buffer.len() > CHUNK_SIZE {
            self.seal(CHUNK_SIZE, false)?;
        }

        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Decrypts an encrypted backup from `source` into `destination`.
///
/// # Errors
///
/// Fails with [`DecryptError::Invalid`] for a file it can't decrypt; `destination` may then hold
/// the chunks before the bad one.
pub fn decrypt(source: impl Read, mut destination: impl Write, key: &Key) -> Result<(), DecryptError> {
    let cipher = cipher(key);
    let mut source = BufReader::with_capacity(CHUNK_SIZE + TAG + 1, source);
    let mut header = [0_u8; HEADER];
    source.read_exact(&mut header).map_err(|_| DecryptError::Invalid)?;
    if &header[..MAGIC.len()] != MAGIC || header[MAGIC.len()] != VERSION {
        return Err(DecryptError::Invalid);
    }
    let mut size = [0_u8; 4];
    size.copy_from_slice(&header[MAGIC.len() + 1..MAGIC.len() + 5]);
    let size = u32::from_be_bytes(size) as usize;
    if size == 0 || size > 64 << 20 {
        return Err(DecryptError::Invalid);
    }
    let prefix = header[HEADER - PREFIX..].to_vec();

    let mut chunk = vec![0_u8; size + TAG];
    for counter in 0..=u32::MAX {
        let read = read_full(&mut source, &mut chunk)?;
        let last = read < chunk.len() || source.fill_buf()?.is_empty();
        if read < TAG {
            return Err(DecryptError::Invalid);
        }
        let (body, tag) = chunk[..read].split_at_mut(read - TAG);
        let tag = Tag::<Aes256Gcm>::try_from(&tag[..]).map_err(|_| DecryptError::Invalid)?;
        cipher
            .decrypt_inout_detached(&nonce(&prefix, counter, last), &header, (&mut *body).into(), &tag)
            .map_err(|_| DecryptError::Invalid)?;
        destination.write_all(body)?;
        if last {
            destination.flush()?;
            return Ok(());
        }
    }

    Err(DecryptError::Invalid)
}

/// Reads until `buffer` is full or the source ends, and returns how many bytes it read.
fn read_full(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut read = 0;
    while read < buffer.len() {
        match source.read(&mut buffer[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }

    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_chunk_boundary() {
        let key = [7_u8; 32];
        for length in [0, 1, CHUNK_SIZE - 1, CHUNK_SIZE, CHUNK_SIZE + 1, 3 * CHUNK_SIZE + 5] {
            let plain: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            let mut writer = EncryptWriter::new(Vec::new(), &key).expect("encrypt");
            for piece in plain.chunks(1000) {
                writer.write_all(piece).expect("write");
            }
            let sealed = writer.finish().expect("finish");

            let mut opened = Vec::new();
            decrypt(&sealed[..], &mut opened, &key).expect("decrypt");
            assert_eq!(opened, plain);

            assert!(matches!(
                decrypt(&sealed[..], Vec::new(), &[8_u8; 32]),
                Err(DecryptError::Invalid)
            ));
            if length > CHUNK_SIZE {
                let truncated = &sealed[..sealed.len() - (CHUNK_SIZE + TAG).min(sealed.len() - HEADER)];
                assert!(decrypt(truncated, Vec::new(), &key).is_err());
            }
        }
    }

    #[test]
    fn parses_keys() {
        assert!(parse_key("base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=").is_ok());
        assert!(parse_key("0123456789abcdef0123456789abcdef").is_ok());
        assert!(parse_key("too-short").is_err());
    }
}

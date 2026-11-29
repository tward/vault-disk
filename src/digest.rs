//! Content digest: the SHA-256 of a byte string, plus a helper that reads
//! a file together with the digest of its bytes.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use crate::atomic::{AtomicErr, Result};
use sha2::{Digest as _, Sha256};

/// SHA-256 of a byte string.
///
/// Identifies file content for conditional operations: read a file with
/// [`read_with_digest`], keep the digest, and later present it to prove the
/// file has not changed.
///
/// The only ways to obtain a [`Digest`] are [`Digest::of`] and parsing a
/// 64-character lowercase hexadecimal string via [`FromStr`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Digest([u8; 32]);

impl Digest {
    /// The SHA-256 of `bytes`.
    pub fn of(bytes: &[u8]) -> Digest {
        Digest(Sha256::digest(bytes).into())
    }

    /// The 32 digest bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for Digest {
    type Err = DigestParseErr;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() != 64 {
            return Err(DigestParseErr(()));
        }
        let mut out = [0u8; 32];
        for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
            out[i] = (hex_value(pair[0]).ok_or(DigestParseErr(()))? << 4)
                | hex_value(pair[1]).ok_or(DigestParseErr(()))?;
        }
        Ok(Digest(out))
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Error returned by [`Digest::from_str`] for any input that is not 64
/// lowercase hexadecimal characters.
#[derive(Debug, thiserror::Error)]
#[error("invalid digest: expected 64 lowercase hexadecimal characters")]
pub struct DigestParseErr(());

/// Read `path` with a single whole-file read and return the bytes together
/// with the [`Digest`] of exactly those bytes.
///
/// Symlinks are followed. Any I/O failure is reported as [`AtomicErr::Io`]
/// carrying `path` as passed, so a missing file yields an error whose
/// source has kind [`std::io::ErrorKind::NotFound`].
pub fn read_with_digest(path: &Path) -> Result<(Vec<u8>, Digest)> {
    let bytes = std::fs::read(path).map_err(|source| AtomicErr::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let digest = Digest::of(&bytes);
    Ok((bytes, digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use tempfile::tempdir;

    const EMPTY_DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC_DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn hash_of_empty_input_matches_known_vector() {
        assert_eq!(Digest::of(b"").to_string(), EMPTY_DIGEST);
    }

    #[test]
    fn hash_of_abc_matches_known_vector() {
        assert_eq!(Digest::of(b"abc").to_string(), ABC_DIGEST);
    }

    #[test]
    fn as_bytes_spells_the_display_hex() {
        let digest = Digest::of(b"abc");
        let mut expected = [0u8; 32];
        for (slot, pair) in ABC_DIGEST.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            expected[slot] = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        assert_eq!(digest.as_bytes(), &expected);
    }

    #[test]
    fn display_then_parse_round_trips() {
        let digest = Digest::of(b"abc");
        assert_eq!(Digest::from_str(&digest.to_string()).unwrap(), digest);
    }

    #[test]
    fn parse_rejects_invalid_forms() {
        assert!(Digest::from_str(&ABC_DIGEST.to_uppercase()).is_err());
        assert!(Digest::from_str(&ABC_DIGEST[..ABC_DIGEST.len() - 1]).is_err());
        assert!(Digest::from_str(&format!("{ABC_DIGEST}0")).is_err());
        assert!(Digest::from_str("").is_err());
        let mut non_hex = ABC_DIGEST.to_string();
        non_hex.replace_range(10..11, "z");
        assert!(Digest::from_str(&non_hex).is_err());
        assert!(Digest::from_str("é").is_err());
    }

    #[test]
    fn parse_rejects_sixty_four_byte_inputs_that_fail_the_hex_check() {
        let non_ascii = "é".repeat(32);
        assert_eq!(non_ascii.len(), 64);
        assert!(Digest::from_str(&non_ascii).is_err());

        let mut spaced = ABC_DIGEST.to_string();
        spaced.replace_range(10..11, " ");
        assert_eq!(spaced.len(), 64);
        assert!(Digest::from_str(&spaced).is_err());

        assert!(Digest::from_str(&format!(" {ABC_DIGEST}")).is_err());
        assert!(Digest::from_str(&format!("{ABC_DIGEST} ")).is_err());

        let hex_prefixed = format!("0x{}", &ABC_DIGEST[..62]);
        assert_eq!(hex_prefixed.len(), 64);
        assert!(Digest::from_str(&hex_prefixed).is_err());

        assert!(Digest::from_str(&format!("0x{ABC_DIGEST}")).is_err());
    }

    #[test]
    fn parse_error_implements_std_error_with_nonempty_message() {
        let err = Digest::from_str("not a digest").unwrap_err();
        let error: Box<dyn std::error::Error> = Box::new(err);
        assert!(!error.to_string().is_empty());
        assert!(!format!("{error:?}").is_empty());
    }

    #[test]
    fn read_with_digest_returns_bytes_and_their_hash() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("file.bin");
        std::fs::write(&path, b"known content").unwrap();

        let (bytes, digest) = read_with_digest(&path).unwrap();

        assert_eq!(bytes, b"known content");
        assert_eq!(digest, Digest::of(b"known content"));
    }

    #[cfg(unix)]
    #[test]
    fn read_with_digest_follows_symlinks() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target.bin");
        let link = dir.path().join("link.bin");
        std::fs::write(&target, b"linked bytes").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let (bytes, digest) = read_with_digest(&link).unwrap();

        assert_eq!(bytes, b"linked bytes");
        assert_eq!(digest, Digest::of(b"linked bytes"));
    }

    #[test]
    fn read_with_digest_missing_path_is_not_found() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("absent.bin");

        let err = read_with_digest(&path).unwrap_err();

        match err {
            AtomicErr::Io { path: got, source } => {
                assert_eq!(got, path);
                assert_eq!(source.kind(), ErrorKind::NotFound);
            }
            other => panic!("expected AtomicErr::Io, got {other:?}"),
        }
    }
}

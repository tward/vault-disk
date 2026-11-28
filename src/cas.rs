//! Compare-and-swap on a content digest: replace or remove a file only if it
//! still holds the content the caller read.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::atomic::{
    AtomicErr, Fsync, TempFileGuard, sync_parent_dir, temp_sibling, write_temp_file,
};
use crate::digest::Digest;

/// Error from a compare-and-swap operation ([`publish_if_unchanged`],
/// [`remove_if_unchanged`]).
///
/// [`CasErr::Conflict`] reports that the file no longer holds the expected
/// content: `path` is the path exactly as the caller passed it, `expected`
/// is the digest the caller presented, and `found` is the digest of the
/// file's actual content.
#[derive(Debug, thiserror::Error)]
pub enum CasErr {
    /// `found` is `None` when no file exists at the path.
    Conflict {
        path: PathBuf,
        expected: Digest,
        found: Option<Digest>,
    },
    Io(#[from] AtomicErr),
}

impl std::fmt::Display for CasErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CasErr::Conflict {
                path,
                expected,
                found,
            } => match found {
                Some(found) => write!(
                    f,
                    "conflict at {}: expected {expected} but found {found}",
                    path.display()
                ),
                None => write!(
                    f,
                    "conflict at {}: expected {expected} but no file exists",
                    path.display()
                ),
            },
            CasErr::Io(source) => write!(f, "{source}"),
        }
    }
}

fn missing_conflict(path: &Path, expected: &Digest) -> CasErr {
    CasErr::Conflict {
        path: path.to_path_buf(),
        expected: *expected,
        found: None,
    }
}

fn io_error(path: &Path, source: io::Error) -> CasErr {
    CasErr::Io(AtomicErr::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Replace `path`'s content with `bytes` only if the file still holds the
/// content identified by `expected`.
///
/// `expected` is the digest of an earlier read of the same file (see
/// [`crate::read_with_digest`]). On a match, `bytes` are written to a temp
/// file beside the file and fsynced, the file is then compared exactly once
/// against `expected`, and the temp file is renamed over the file, after
/// which the parent directory is fsynced. A successful call issues exactly
/// two fsyncs, and a call that returns with success or any error leaves no
/// temp file.
///
/// Symlinks are followed: when `path` is a symlink, the file it resolves to
/// is replaced and the symlink is left in place. The replacement carries
/// over the resolved file's permission bits and nothing else.
///
/// The digest comparison and the rename are two steps: a writer that ignores
/// the lock and writes between them is overwritten. This function takes no
/// lock and does not retry; the caller holds the lock (see [`crate::lock`])
/// on a separate lock file from its read to its publish, because the lock
/// file is never the file being published.
#[must_use = "a conflict means the content was not published"]
pub fn publish_if_unchanged(
    path: &Path,
    expected: &Digest,
    bytes: &[u8],
) -> Result<Digest, CasErr> {
    let resolved = match std::fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(missing_conflict(path, expected));
        }
        Err(source) => return Err(io_error(path, source)),
    };

    let mode: Option<u32> = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(&resolved).map_err(|source| {
                if source.kind() == io::ErrorKind::NotFound {
                    missing_conflict(path, expected)
                } else {
                    io_error(&resolved, source)
                }
            })?;
            Some(metadata.mode() & 0o7777)
        }
        #[cfg(not(unix))]
        None
    };

    let tmp = temp_sibling(&resolved);
    let mut temp_guard = TempFileGuard::new(tmp.clone());
    write_temp_file(&tmp, Fsync::Durable, mode, |writer| {
        writer.write_all(bytes).map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })
    .map_err(CasErr::Io)?;

    let current = match std::fs::read(&resolved) {
        Ok(current) => current,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(missing_conflict(path, expected));
        }
        Err(source) => return Err(io_error(&resolved, source)),
    };
    let found = Digest::of(&current);
    if found != *expected {
        return Err(CasErr::Conflict {
            path: path.to_path_buf(),
            expected: *expected,
            found: Some(found),
        });
    }

    std::fs::rename(&tmp, &resolved).map_err(|source| io_error(&resolved, source))?;
    temp_guard.disarm();
    sync_parent_dir(&resolved).map_err(CasErr::Io)?;
    Ok(Digest::of(bytes))
}

/// Remove `path` only if its content is still identified by `expected`.
///
/// `expected` is the digest of an earlier read of the same file (see
/// [`crate::read_with_digest`]). On a match, the directory entry at `path`
/// is removed and the parent directory fsynced, so a successful call issues
/// exactly one fsync.
///
/// The read follows symlinks: when `path` is a symlink, the target's
/// content is compared and the link itself is removed, leaving the target.
///
/// The digest comparison and the removal are two steps: a writer that
/// ignores the lock and writes between them is removed along with its bytes.
/// This function takes no lock and does not retry; the caller holds the lock
/// (see [`crate::lock`]) on a separate lock file from its read to its
/// remove, because the lock file is never the file being removed.
pub fn remove_if_unchanged(path: &Path, expected: &Digest) -> Result<(), CasErr> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(missing_conflict(path, expected));
        }
        Err(source) => return Err(io_error(path, source)),
    };
    let found = Digest::of(&bytes);
    if found != *expected {
        return Err(CasErr::Conflict {
            path: path.to_path_buf(),
            expected: *expected,
            found: Some(found),
        });
    }
    std::fs::remove_file(path).map_err(|source| io_error(path, source))?;
    sync_parent_dir(path).map_err(CasErr::Io)?;
    Ok(())
}

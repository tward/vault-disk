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
///
/// [`CasErr::Io`] wraps the [`AtomicErr`] of the step that failed. Its path
/// is the one that step was working on, which is not always the path the
/// caller passed. For [`publish_if_unchanged`] that is the caller's path
/// when resolution fails, and afterwards the resolved file, its temp file,
/// or its parent directory.
#[derive(Debug, thiserror::Error)]
pub enum CasErr {
    /// `found` is `None` when no file exists at the path.
    #[error(
        "conflict at {}: expected {} but {}",
        path.display(),
        expected,
        found.map_or_else(
            || "no file exists".to_string(),
            |found| format!("found {found}")
        )
    )]
    Conflict {
        path: PathBuf,
        expected: Digest,
        found: Option<Digest>,
    },
    #[error(transparent)]
    Io(#[from] AtomicErr),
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
/// [`crate::read_with_digest`]). The path is first resolved with
/// `canonicalize`, and a file missing at this point returns
/// [`CasErr::Conflict`] with `found` set to `None`. Any other `canonicalize`
/// error returns [`CasErr::Io`], before any temp file exists and with no fsync.
/// After `canonicalize` succeeds, the resolved file's metadata is read on Unix,
/// for its permission bits. A file missing at that step returns
/// [`CasErr::Conflict`] with `found` set to `None`, and any other error at
/// that step returns [`CasErr::Io`]. Both outcomes, like the missing file at
/// resolution, happen before any temp file exists and with no fsync issued.
/// A call that passes both steps writes `bytes` to a temp file beside the
/// resolved file and fsyncs that temp file before comparing (the first fsync).
/// The file is then read and compared exactly once against `expected`; on
/// a mismatch the call returns [`CasErr::Conflict`], having issued one fsync
/// and removed its temp file on return. If the file disappears after the temp
/// file is written, the read of it fails and the call returns
/// [`CasErr::Conflict`] with `found` set to `None`, having issued one fsync
/// and removed its temp file on return. On a match the temp file is renamed
/// over the file, after which the parent directory is fsynced. A successful
/// call issues exactly two fsyncs, and a call that returns with success or any
/// error leaves no temp file.
///
/// A [`CasErr::Io`] does not always mean the file is unchanged. The parent
/// directory fsync runs after the rename, so a failure there returns `Io`
/// with the new content already in place.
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
    write_temp_file(
        &tmp,
        Fsync::Durable,
        mode,
        Some(crate::failpoint::Stage::PublishTempWritten),
        |writer| {
            writer.write_all(bytes).map_err(|source| AtomicErr::Io {
                path: tmp.to_path_buf(),
                source,
            })
        },
    )
    .map_err(CasErr::Io)?;
    crate::failpoint::reached(crate::failpoint::Stage::PublishTempSynced);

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
    crate::failpoint::reached(crate::failpoint::Stage::PublishRenamed);
    sync_parent_dir(&resolved).map_err(CasErr::Io)?;
    Ok(Digest::of(bytes))
}

/// Remove `path` only if its content is still identified by `expected`.
///
/// `expected` is the digest of an earlier read of the same file (see
/// [`crate::read_with_digest`]). On a match, the directory entry at `path`
/// is removed and the parent directory fsynced, so a successful call issues
/// exactly one fsync. A conflict, from a stale digest or from a missing file,
/// returns [`CasErr::Conflict`] before anything is removed and with no fsync;
/// for a missing file, `found` is `None`. A read error other than a missing
/// file returns [`CasErr::Io`] before anything is removed and with no fsync.
/// A file that disappears between the comparison and the removal is also a
/// [`CasErr::Conflict`] with `found` set to `None`: this call removed
/// nothing and issued no fsync.
///
/// A [`CasErr::Io`] does not always mean the entry is still there. The
/// parent directory fsync runs after the removal, so a failure there returns
/// `Io` with the entry already removed.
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
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(missing_conflict(path, expected));
        }
        Err(source) => return Err(io_error(path, source)),
    }
    sync_parent_dir(path).map_err(CasErr::Io)?;
    Ok(())
}

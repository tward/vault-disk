//! Create a file that must not already exist, making it visible only when
//! it is complete.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::atomic::{
    AtomicErr, Fsync, TempFileGuard, sync_parent_dir, temp_sibling, write_temp_file,
};
use crate::digest::Digest;

/// Error from [`create_exclusive`].
///
/// [`CreateErr::AlreadyExists`] reports that something already exists at
/// the path and was left untouched; `path` is the path exactly as the
/// caller passed it. [`CreateErr::Io`] wraps the [`AtomicErr`] of a
/// directory or filesystem failure, whose message names the path it failed
/// on.
#[derive(Debug, thiserror::Error)]
pub enum CreateErr {
    /// Something already exists at `path`.
    #[error("already exists: {}", path.display())]
    AlreadyExists { path: PathBuf },
    /// A directory or filesystem failure while creating the file.
    #[error(transparent)]
    Io(#[from] AtomicErr),
}

/// Create `path` with `bytes`, failing if anything already exists at
/// `path`.
///
/// The bytes are written to a temp file beside `path` and fsynced, and the
/// temp file is then hard-linked onto `path`. The link is the only point at
/// which `path` becomes visible, and a hard link onto an existing entry
/// fails, so nothing is ever replaced and a reader sees the file complete
/// or not at all: of several concurrent creators, at most one succeeds.
/// Missing parent directories are created. The file is opened with no
/// explicit mode, so it gets the process default permissions. A successful
/// call issues exactly two fsyncs, the temp file and the parent directory
/// after the temp file is removed. A call that returns leaves no temp file
/// behind, with the one exception described below.
///
/// A hard link that fails for any other reason, for example on a
/// filesystem without hard-link support, returns [`CreateErr::Io`] with
/// nothing at `path` and no temp file left; there is no fallback that
/// could expose an empty or partial file.
///
/// A [`CreateErr::Io`] does not always mean nothing was created. The temp
/// file is removed and the parent directory fsynced after the link, so a
/// failure in either step returns `Io` with the complete file already at
/// `path`. A failed removal is the exception above: it also leaves the temp
/// file behind.
///
/// # Example
///
/// ```
/// let dir = tempfile::tempdir().unwrap();
/// let path = dir.path().join("example.bin");
///
/// let digest = vault_disk::create_exclusive(&path, b"hello").unwrap();
/// assert_eq!(digest, vault_disk::Digest::of(b"hello"));
/// assert_eq!(std::fs::read(&path).unwrap(), b"hello");
///
/// // The file is already there, so a second create fails without touching it.
/// let err = vault_disk::create_exclusive(&path, b"again").unwrap_err();
/// assert!(matches!(err, vault_disk::CreateErr::AlreadyExists { .. }));
/// assert_eq!(std::fs::read(&path).unwrap(), b"hello");
/// ```
pub fn create_exclusive(path: &Path, bytes: &[u8]) -> Result<Digest, CreateErr> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| {
            CreateErr::Io(AtomicErr::Io {
                path: parent.to_path_buf(),
                source,
            })
        })?;
    }

    let tmp = temp_sibling(path);
    let mut temp_guard = TempFileGuard::new(tmp.clone());
    write_temp_file(&tmp, Fsync::Durable, None, None, |writer| {
        writer.write_all(bytes).map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })?;
    crate::failpoint::reached(crate::failpoint::Stage::CreateTempSynced);

    std::fs::hard_link(&tmp, path).map_err(|source| {
        if source.kind() == io::ErrorKind::AlreadyExists {
            CreateErr::AlreadyExists {
                path: path.to_path_buf(),
            }
        } else {
            CreateErr::Io(AtomicErr::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    })?;
    temp_guard.disarm();
    crate::failpoint::reached(crate::failpoint::Stage::CreatePublished);

    std::fs::remove_file(&tmp).map_err(|source| {
        CreateErr::Io(AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })?;

    sync_parent_dir(path)?;
    Ok(Digest::of(bytes))
}

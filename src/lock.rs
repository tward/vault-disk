//! Per-path exclusive advisory lock with bounded waiting.
//!
//! Processes that share files take this lock briefly so that
//! read-modify-write sequences against shared state cannot interleave.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Carried over unchanged; not derived here.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LOCK_BACKOFF: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
pub enum LockErr {
    #[error("could not open lock {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not acquire lock {path}: {source}")]
    Acquire {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "timed out after {waited:?} acquiring lock {path}; another process may hold it (run `fuser {path}` to find it)"
    )]
    Timeout { path: PathBuf, waited: Duration },
}

pub type Result<T> = std::result::Result<T, LockErr>;

/// Holds an exclusive advisory lock on the named lock file. The lock file is
/// created, with its parent directories, when missing and is never removed.
/// The lock is released when the guard is dropped (or the process exits).
pub struct PathLock {
    file: File,
    path: PathBuf,
}

impl PathLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_with_timeout(path, LOCK_TIMEOUT)
    }

    /// Acquire the lock within a caller-selected bound.
    pub fn acquire_with_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        Self::acquire_with_deadline(path, timeout)
    }

    /// Attempt one immediate acquisition without sleeping or retrying.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let file = open_lock_file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                file,
                path: path.to_path_buf(),
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(source)) => Err(LockErr::Acquire {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn acquire_with_deadline(path: &Path, timeout: Duration) -> Result<Self> {
        let file = open_lock_file(path)?;

        let started = Instant::now();
        let mut backoff = Duration::from_millis(1);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    let elapsed = started.elapsed();
                    if elapsed >= timeout {
                        return Err(LockErr::Timeout {
                            path: path.to_path_buf(),
                            waited: elapsed,
                        });
                    }
                    std::thread::sleep(backoff.min(timeout - elapsed));
                    backoff = (backoff * 2).min(MAX_LOCK_BACKOFF);
                }
                Err(std::fs::TryLockError::Error(source)) => {
                    return Err(LockErr::Acquire {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            }
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| LockErr::Open {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|source| LockErr::Open {
            path: path.to_path_buf(),
            source,
        })
}

impl Drop for PathLock {
    fn drop(&mut self) {
        // Best-effort unlock; failure here is unrecoverable and would only
        // mean the lock is released on process exit instead.
        let _ = self.file.unlock();
    }
}

impl std::fmt::Debug for PathLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathLock")
            .field("path", &self.path)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_can_be_reacquired_after_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");

        drop(PathLock::acquire(&path).unwrap());
        PathLock::acquire(&path).unwrap();
    }

    #[test]
    fn try_acquire_reports_contention_and_reacquires_after_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let held = PathLock::acquire(&path).unwrap();

        assert!(PathLock::try_acquire(&path).unwrap().is_none());
        drop(held);
        assert!(PathLock::try_acquire(&path).unwrap().is_some());
    }

    #[test]
    fn contended_lock_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let _held = PathLock::acquire(&path).unwrap();

        let error = PathLock::acquire_with_timeout(&path, Duration::from_millis(50))
            .expect_err("held lock should time out");
        assert!(matches!(&error, LockErr::Timeout { .. }));
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("fuser"), "{message}");
    }

    #[test]
    fn contended_lock_retries_until_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let held = PathLock::acquire(&path).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(held);
        });

        PathLock::acquire_with_timeout(&path, Duration::from_secs(1)).unwrap();
        releaser.join().unwrap();
    }

    #[test]
    fn acquire_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing/nested/test.lock");
        assert!(!path.parent().unwrap().exists());

        let _lock = PathLock::acquire(&path).unwrap();

        assert!(path.exists());
    }

    #[test]
    fn debug_output_names_path_lock_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.lock");
        let lock = PathLock::acquire(&path).unwrap();

        let formatted = format!("{lock:?}");
        assert!(formatted.contains("PathLock"), "{formatted}");
        assert!(formatted.contains("test.lock"), "{formatted}");
    }

    #[test]
    fn lock_timeout_is_thirty_seconds() {
        assert_eq!(LOCK_TIMEOUT, Duration::from_secs(30));
    }

    #[test]
    fn error_messages_use_exact_wording() {
        let path = PathBuf::from("/tmp/example/test.lock");

        assert_eq!(
            LockErr::Open {
                path: path.clone(),
                source: io::Error::new(io::ErrorKind::PermissionDenied, "denied")
            }
            .to_string(),
            "could not open lock /tmp/example/test.lock: denied",
        );
        assert_eq!(
            LockErr::Acquire {
                path: path.clone(),
                source: io::Error::new(io::ErrorKind::PermissionDenied, "denied")
            }
            .to_string(),
            "could not acquire lock /tmp/example/test.lock: denied",
        );
        assert_eq!(
            LockErr::Timeout {
                path,
                waited: Duration::from_secs(12)
            }
            .to_string(),
            "timed out after 12s acquiring lock /tmp/example/test.lock; another process may hold it (run `fuser /tmp/example/test.lock` to find it)",
        );
    }
}

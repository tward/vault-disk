//! Whole-file publish, append, and sync primitives.
//!
//! Apart from [`link_executable_atomically`], this module's whole-file
//! writers fall into two classes:
//!
//! - durable writes, headed by [`write_temp_then_rename`] and its siblings,
//!   fsync the temp file before the rename and the parent directory after
//!   it;
//! - cache writes, headed by [`write_temp_then_rename_cache`] and its
//!   siblings, skip both fsyncs and stay rename-atomic.
//!
//! [`append_record_bytes`] is a separate primitive for append-only logs,
//! outside the whole-file classes: one `write()` per record, no fsync on the
//! record itself.
//!
//! A whole-file write in this module goes to a temp file named
//! `.<file name>.tmp.<pid>.<nonce>` in the destination's directory, then a
//! rename puts it at the destination: a reader sees the old file or the new
//! one, never a partial one.
//! [`publish_if_unchanged`](crate::publish_if_unchanged) also publishes
//! through a temp file and a rename, and documents its own fsyncs.
//!
//! One other whole-file writer publishes differently.
//! [`create_exclusive`](crate::create_exclusive) writes a temp file of the
//! same name shape and publishes it by hard link, not by rename.
//!
//! [`link_executable_atomically`] publishes by renaming a temp name, like
//! the rest of the module. On its hard-link path the temp name is a hard
//! link to the source, so it fsyncs only the parent directory. On its
//! copy fallback it writes the source's bytes to a mode-0755 temp file,
//! fsyncs that temp file, and then fsyncs the parent directory.
//!
//! Every fsync in the crate lives in this module and is counted through
//! `testkit`; `tests/invariants.rs` checks that each sync call is counted.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// The error type of this module's operations. `Io` carries the path the
/// failing step was working on (which can be the destination, its temp file,
/// the link source, or the parent directory) and the underlying I/O error.
/// `Json` wraps a serialization failure from the JSON writers.
#[derive(Debug, thiserror::Error)]
pub enum AtomicErr {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// The result alias of this module, with [`AtomicErr`] as its error type.
pub type Result<T> = std::result::Result<T, AtomicErr>;

/// Write raw bytes to `path` via a same-directory temp file followed by an
/// atomic rename. The temp file is fsynced before the rename and the parent
/// directory after it. For callers that own their own encoding; JSON callers
/// prefer [`write_temp_then_rename`].
#[must_use = "durability barrier; check the result"]
pub fn write_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, None, |writer, tmp| {
        writer.write_all(bytes).map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })
}

/// Write pre-serialized cache bytes through temp+rename without fsync. This
/// is the raw-byte twin of [`write_temp_then_rename_cache`] for callers that
/// must reuse one serialization for content comparison and publication.
pub fn write_cache_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Skip, None, |writer, tmp| {
        writer.write_all(bytes).map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })
}

/// Write executable bytes through a mode-0755 temp file and atomically rename
/// it into place. The executable mode is present as soon as the destination
/// becomes visible.
#[must_use = "durability barrier; check the result"]
pub fn write_executable_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_whole_file(path, Fsync::Durable, Some(0o755), |writer, tmp| {
        writer.write_all(bytes).map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })
}

/// Atomically replace `dst` with a hardlink to the executable at `src`.
/// When the hard link succeeds, the call fsyncs only the parent directory:
/// one fsync, because the link adds a name for an inode whose data this
/// call did not write. When the hard link fails, for any reason, the bytes
/// of `src` are copied into a mode-0755 temp file, and that path fsyncs the
/// temp file and then the parent directory: two fsyncs.
#[must_use = "durability barrier; check the result"]
pub fn link_executable_atomically(src: &Path, dst: &Path) -> Result<()> {
    publish_temp(dst, Fsync::Durable, |tmp| {
        if std::fs::hard_link(src, tmp).is_err() {
            let bytes = std::fs::read(src).map_err(|source| AtomicErr::Io {
                path: src.to_path_buf(),
                source,
            })?;
            write_temp_file(tmp, Fsync::Durable, Some(0o755), None, |writer| {
                writer.write_all(&bytes).map_err(|source| AtomicErr::Io {
                    path: tmp.to_path_buf(),
                    source,
                })
            })?;
        }
        Ok(())
    })
}

/// Whether a temp+rename write fsyncs before it becomes observable.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fsync {
    /// fsync the temp file and the parent dir; survives power loss. For
    /// state where losing the last write would be a real loss.
    Durable,
    /// Skip both fsyncs. The rename stays atomic (a reader never sees a torn
    /// file), but the write is not crash-durable.
    Skip,
}

pub(crate) struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        TempFileGuard { path, active: true }
    }

    pub(crate) fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Write `value` as pretty JSON to `path` via a same-directory temp file
/// followed by an atomic rename. The temp file is fsynced before the rename
/// and the parent directory after it. Missing parent directories are created.
#[must_use = "durability barrier; check the result"]
pub fn write_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, None)
}

/// Like [`write_temp_then_rename`], but the temp file is created and renamed
/// with mode 0600. Use for plaintext secret caches.
#[must_use = "durability barrier; check the result"]
pub fn write_private_temp_then_rename<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Durable, JsonStyle::Pretty, Some(0o600))
}

/// Like [`write_temp_then_rename`] but skips the temp-file and parent-dir
/// fsyncs. For files whose correctness rides rename atomicity rather than
/// crash durability, where two fsyncs per write would only add latency to a
/// frequently rewritten file. The rename is still atomic, so a reader never
/// sees a torn file.
pub fn write_temp_then_rename_cache<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Pretty, None)
}

/// A cache-class file that is missing or unreadable reads as its default.
pub fn read_json_cache<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Like [`write_temp_then_rename_cache`] but emits compact JSON. Use for
/// large rebuilt caches where human-readable formatting materially affects
/// size.
pub fn write_temp_then_rename_cache_compact<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_temp_then_rename_with(path, value, Fsync::Skip, JsonStyle::Compact, None)
}

#[derive(Clone, Copy)]
enum JsonStyle {
    Pretty,
    Compact,
}

fn write_temp_then_rename_with<T: Serialize>(
    path: &Path,
    value: &T,
    fsync: Fsync,
    style: JsonStyle,
    mode: Option<u32>,
) -> Result<()> {
    replace_whole_file(path, fsync, mode, |writer, tmp| {
        match style {
            JsonStyle::Pretty => serde_json::to_writer_pretty(&mut *writer, value)?,
            JsonStyle::Compact => serde_json::to_writer(&mut *writer, value)?,
        }
        writer.write_all(b"\n").map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })
    })
}

fn replace_whole_file(
    path: &Path,
    fsync: Fsync,
    mode: Option<u32>,
    encode: impl FnOnce(&mut BufWriter<File>, &Path) -> Result<()>,
) -> Result<()> {
    publish_temp(path, fsync, |tmp| {
        write_temp_file(tmp, fsync, mode, None, |writer| encode(writer, tmp))
    })
}

pub(crate) fn write_temp_file(
    tmp: &Path,
    fsync: Fsync,
    mode: Option<u32>,
    after_flush: Option<crate::failpoint::Stage>,
    encode: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    let file = create_temp_file(tmp, mode).map_err(|source| AtomicErr::Io {
        path: tmp.to_path_buf(),
        source,
    })?;
    let mut writer = BufWriter::new(file);
    encode(&mut writer)?;
    let file = writer.into_inner().map_err(|source| AtomicErr::Io {
        path: tmp.to_path_buf(),
        source: source.into_error(),
    })?;
    if let Some(stage) = after_flush {
        crate::failpoint::reached(stage);
    }
    if fsync == Fsync::Durable {
        testkit::count_fsync();
        file.sync_all().map_err(|source| AtomicErr::Io {
            path: tmp.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn publish_temp(
    path: &Path,
    fsync: Fsync,
    materialize: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| AtomicErr::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp = temp_sibling(path);
    let mut temp_guard = TempFileGuard::new(tmp.clone());
    materialize(&tmp)?;
    crate::failpoint::reached(crate::failpoint::Stage::ReplaceBeforeRename);
    std::fs::rename(&tmp, path).map_err(|source| AtomicErr::Io {
        path: path.to_path_buf(),
        source,
    })?;
    // POSIX rename is a successful no-op when temp and destination are
    // hardlinks to the same inode. In the replacement case temp is absent.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(AtomicErr::Io { path: tmp, source });
        }
    }
    temp_guard.disarm();
    if fsync == Fsync::Durable {
        sync_parent_dir(path)?;
    }
    Ok(())
}

pub(crate) fn create_temp_file(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(file)
}

/// Append one pre-encoded record to `path` with a single `write()` call.
///
/// One `write()` call per record keeps a partial write from fragmenting the
/// file. A parent-directory sync runs when the append creates the file, so
/// file *existence* stays durable; the record itself carries no fsync.
#[must_use = "durability barrier; check the result"]
pub fn append_record_bytes(path: &Path, line: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AtomicErr::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let first_create = !path.exists();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| AtomicErr::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
    file.write_all(line).map_err(|e| AtomicErr::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    if first_create {
        sync_parent_dir(path)?;
    }
    Ok(())
}

/// fdatasync `path`: one data sync of the file.
#[must_use = "durability barrier; check the result"]
pub fn sync_file_data(path: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| AtomicErr::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
    testkit::count_fsync();
    file.sync_data().map_err(|e| AtomicErr::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

/// Truncate `path` to `len` bytes and fsync the data. The caller is
/// responsible for serializing concurrent writes.
#[must_use = "durability barrier; check the result"]
pub fn truncate_file(path: &Path, len: u64) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| AtomicErr::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
    file.set_len(len).map_err(|e| AtomicErr::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    testkit::count_fsync();
    file.sync_data().map_err(|e| AtomicErr::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

/// Sync the directory holding `path`'s final entry, so a rename, link, or
/// unlink of that entry stays durable. A normal parent is synced; an empty
/// parent, which a bare file name such as `f.bin` produces, syncs the
/// current directory; and a path with no parent at all (the root or the
/// empty path) returns success without a sync.
pub(crate) fn sync_parent_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return sync_dir(Path::new("."));
    }
    sync_dir(parent)
}

/// Remove temp siblings of `path` whose modification time is at least
/// `min_age` in the past, and return how many were removed. A sibling is any
/// entry in `path`'s directory whose name starts with `.<file name>.tmp.`;
/// the pid and nonce are not inspected. The age test therefore applies to
/// temp siblings written by any process. `min_age` is the only thing that
/// keeps the sweep away from a write still in progress, in this process or
/// another. A bare file name scans the current directory, and a path with
/// no parent at all (the root or the empty path) returns 0.
pub fn sweep_stale_temp_siblings(path: &Path, min_age: Duration) -> usize {
    let Some(parent) = path.parent() else {
        return 0;
    };
    let scan_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return 0;
    };
    let prefix = format!(".{file_name}.tmp.");
    let Ok(entries) = std::fs::read_dir(scan_dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        let old_enough = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= min_age);
        if old_enough && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Whether `name` matches the accepted temp name shape: the name contains
/// `.tmp.`, and the last occurrence is not at the very start, so at least
/// one character precedes it; the text after that last `.tmp.` is
/// `<pid>.<nonce>`, split at its first `.`; `<pid>` is one or more ASCII
/// digits; and `<nonce>` is exactly 32 ASCII hexadecimal digits, in either
/// case. A leading dot is not required, and what precedes `.tmp.` is not
/// checked beyond being non-empty.
pub fn is_orphan_temp_name(name: &str) -> bool {
    let Some(idx) = name.rfind(".tmp.") else {
        return false;
    };
    if idx == 0 {
        return false;
    }
    let tail = &name[idx + ".tmp.".len()..];
    let Some((pid, nonce)) = tail.split_once('.') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && nonce.len() == 32
        && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

/// fsync a directory so its rename/unlink operations are durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    let handle = File::open(dir).map_err(|e| AtomicErr::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;
    testkit::count_fsync();
    handle.sync_all().map_err(|e| AtomicErr::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;
    Ok(())
}

/// Test-only observability seam. Every fsync in the crate funnels through
/// this module, so one relaxed counter beside each sync site lets a test in
/// a child process prove "zero fsyncs on the cache path" from the
/// integration test binary, where `cfg(test)` statics in this crate are
/// invisible. The counter is per-process.
#[doc(hidden)]
pub mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    static FSYNCS: AtomicU64 = AtomicU64::new(0);

    /// File and directory fsync syscalls issued since process start.
    pub fn fsync_count() -> u64 {
        FSYNCS.load(Ordering::Relaxed)
    }

    pub(super) fn count_fsync() {
        FSYNCS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn temp_sibling(path: &Path) -> PathBuf {
    let pid = std::process::id();
    let nonce = uuid::Uuid::now_v7().simple();
    let file_name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    let mut name = std::ffi::OsString::from(".");
    name.push(file_name);
    name.push(format!(".tmp.{pid}.{nonce}"));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    /// The name of every entry in `dir`. Panics when the directory cannot
    /// be opened, when an entry cannot be read, or when a name is not
    /// UTF-8; it drops no entry.
    fn entry_names(dir: &Path) -> Vec<String> {
        let read_dir = std::fs::read_dir(dir).unwrap_or_else(|err| {
            panic!("cannot open directory {} for reading: {err}", dir.display())
        });
        let mut names = Vec::new();
        for entry in read_dir {
            let entry = entry.unwrap_or_else(|err| {
                panic!("cannot read an entry of directory {}: {err}", dir.display())
            });
            let name = entry.file_name();
            names.push(name.into_string().unwrap_or_else(|name| {
                panic!(
                    "entry name in directory {} is not UTF-8: {name:?}",
                    dir.display()
                )
            }));
        }
        names
    }

    #[test]
    fn temp_rename_writes_pretty_json_with_trailing_newline() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/file.json");
        write_temp_then_rename(&path, &json!({ "a": 1, "b": "two" })).unwrap();
        let read = std::fs::read_to_string(&path).unwrap();
        assert!(read.ends_with('\n'));
        let parsed: serde_json::Value = serde_json::from_str(&read).unwrap();
        assert_eq!(parsed["a"], 1);
    }

    #[test]
    fn temp_rename_cache_compact_writes_single_line_json() {
        #[derive(Serialize)]
        struct Sample {
            a: u8,
            b: &'static str,
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("cache.json");
        write_temp_then_rename_cache_compact(&path, &Sample { a: 1, b: "two" }).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"a":1,"b":"two"}"#.to_owned() + "\n"
        );
    }

    #[test]
    fn raw_atomic_write_preserves_bytes_without_newline() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("raw.bin");

        write_bytes_atomically(&path, b"raw bytes").unwrap();

        assert_eq!(std::fs::read(path).unwrap(), b"raw bytes");
    }

    #[test]
    fn executable_link_replaces_destination_and_survives_source_sweep() {
        let dir = tempdir().unwrap();
        let source_dir = dir.path().join("source/old");
        let source = source_dir.join("tool");
        let destination = dir.path().join("dest/a/tool");
        write_executable_bytes_atomically(&source, b"stable build").unwrap();
        write_executable_bytes_atomically(&destination, b"obsolete build").unwrap();

        link_executable_atomically(&source, &destination).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                std::fs::metadata(&source).unwrap().ino(),
                std::fs::metadata(&destination).unwrap().ino(),
            );
        }
        std::fs::remove_dir_all(source_dir).unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"stable build");
    }

    #[test]
    fn executable_link_idempotency_leaves_no_temp_sibling() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source/current/tool");
        let destination = dir.path().join("dest/b/tool");
        write_executable_bytes_atomically(&source, b"stable build").unwrap();

        link_executable_atomically(&source, &destination).unwrap();
        link_executable_atomically(&source, &destination).unwrap();

        let temp_count = entry_names(destination.parent().unwrap())
            .iter()
            .filter(|name| name.starts_with(".tool.tmp."))
            .count();
        assert_eq!(temp_count, 0);
        assert_eq!(std::fs::read(destination).unwrap(), b"stable build");
    }

    #[test]
    fn temp_name_is_dotted_with_pid_and_nonce() {
        let dir = tempdir().unwrap();
        let destination = dir.path().join("file.json");
        let tmp = temp_sibling(&destination);

        assert_eq!(tmp.parent(), Some(dir.path()));
        let name = tmp.file_name().expect("temp file name").to_str().unwrap();
        let expected_prefix = format!(".file.json.tmp.{}.", std::process::id());
        assert!(name.starts_with(&expected_prefix), "name: {name}");
        let nonce = &name[expected_prefix.len()..];
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(is_orphan_temp_name(name));

        std::fs::write(&tmp, b"stale temp").unwrap();
        let removed = sweep_stale_temp_siblings(&destination, Duration::ZERO);
        assert_eq!(removed, 1);
        assert!(!tmp.exists());
    }

    #[cfg(unix)]
    #[test]
    fn private_replacement_enforces_owner_only_mode() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("private.json");

        write_private_temp_then_rename(&path, &json!({ "private": true })).unwrap();

        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn failed_temp_rename_cleans_its_temp_file() {
        struct Broken;

        impl serde::Serialize for Broken {
            fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                Err(serde::ser::Error::custom("boom"))
            }
        }

        let dir = tempdir().unwrap();
        let path = dir.path().join("file.json");

        let _ = write_temp_then_rename_cache(&path, &Broken).unwrap_err();

        let names = entry_names(dir.path());
        let leftovers: Vec<String> = names
            .into_iter()
            .filter(|name| name.starts_with(".file.json.tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn stale_temp_sibling_sweep_keeps_other_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("file.json");
        let stale = dir.path().join(".file.json.tmp.1.dead");
        let other = dir.path().join(".other.json.tmp.1.dead");
        std::fs::write(&stale, b"stale").unwrap();
        std::fs::write(&other, b"other").unwrap();

        let removed = sweep_stale_temp_siblings(&path, Duration::ZERO);

        assert_eq!(removed, 1);
        assert!(!stale.exists());
        assert!(other.exists());
    }

    #[test]
    fn append_record_bytes_appends_verbatim() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        append_record_bytes(&path, b"first\n").unwrap();
        append_record_bytes(&path, b"second\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first\nsecond\n");
    }

    #[test]
    fn truncate_file_cuts_to_the_requested_length() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        append_record_bytes(&path, b"keep\ncut\n").unwrap();
        truncate_file(&path, 5).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"keep\n");
    }

    #[test]
    fn bare_relative_name_syncs_the_current_directory() {
        sync_parent_dir(Path::new("f.bin")).unwrap();
    }

    #[test]
    fn path_without_parent_returns_ok_without_a_sync() {
        sync_parent_dir(Path::new("/")).unwrap();
        sync_parent_dir(Path::new("")).unwrap();
    }

    #[test]
    fn entry_names_panics_naming_a_missing_directory() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("never-created");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = entry_names(&missing);
        }));
        let payload = match result {
            Ok(()) => panic!("the call returned normally; it was expected to panic"),
            Err(payload) => payload,
        };
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_else(|| panic!("the panic payload is not a String"));
        let missing_display = missing.display().to_string();
        assert!(
            message.contains(&missing_display),
            "the failure must name the missing directory as Path::display renders it:\n{message}"
        );
    }
}

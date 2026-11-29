//! Integration tests for compare-and-swap on a content digest.

mod support;

use std::path::Path;

use support::{child_role, dir_entry_names, run_isolated};
use vault_disk::atomic::{AtomicErr, testkit};
use vault_disk::{CasErr, Digest, publish_if_unchanged, read_with_digest, remove_if_unchanged};

/// Assert that no entry in `dir` is a temp sibling of `file_name`, i.e. no
/// name starting with `.<file_name>.tmp.`.
fn assert_no_temp_file(dir: &Path, file_name: &str) {
    let prefix = format!(".{file_name}.tmp.");
    let leftovers: Vec<String> = dir_entry_names(dir)
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

/// Assert that `err` is a `CasErr::Conflict` carrying the path exactly as
/// passed, the digest presented, and the given `found`.
fn expect_conflict(err: CasErr, path: &Path, expected: Digest, found: Option<Digest>) {
    match err {
        CasErr::Conflict {
            path: got_path,
            expected: got_expected,
            found: got_found,
        } => {
            assert_eq!(
                got_path,
                path.to_path_buf(),
                "conflict must carry the path as passed"
            );
            assert_eq!(
                got_expected, expected,
                "conflict must carry the digest presented"
            );
            assert_eq!(got_found, found);
        }
        other => panic!("expected CasErr::Conflict, got {other:?}"),
    }
}

#[test]
fn cas_err_implements_std_error() {
    fn assert_error<T: std::error::Error + 'static>() {}
    assert_error::<CasErr>();
}

#[test]
fn cas_err_io_variant_is_transparent() {
    let inner = std::io::Error::other("underlying failure");
    let err = CasErr::Io(AtomicErr::Io {
        path: std::path::PathBuf::from("file.bin"),
        source: inner,
    });

    // Display delegates to the wrapped error, so a chain printer does not
    // repeat the AtomicErr message.
    assert_eq!(
        err.to_string(),
        "cannot access file.bin: underlying failure"
    );

    // source() reaches the io::Error directly, so a downcast to io::Error
    // succeeds.
    let source = std::error::Error::source(&err).expect("Io variant has a source");
    let io_err = source
        .downcast_ref::<std::io::Error>()
        .expect("source() must downcast to io::Error");
    assert_eq!(io_err.kind(), std::io::ErrorKind::Other);
    assert_eq!(io_err.to_string(), "underlying failure");
}

#[test]
fn conflict_message_renders_found_or_no_file() {
    let dir = tempfile::tempdir().unwrap();

    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"actual content").unwrap();
    let expected = Digest::of(b"something else");
    let err = remove_if_unchanged(&path, &expected).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "conflict at {}: expected {} but found {}",
            path.display(),
            expected,
            Digest::of(b"actual content")
        )
    );

    let absent = dir.path().join("absent.bin");
    let expected = Digest::of(b"whatever");
    let err = remove_if_unchanged(&absent, &expected).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "conflict at {}: expected {} but no file exists",
            absent.display(),
            expected
        )
    );
}

#[test]
fn publish_matching_digest_replaces_file_with_two_fsyncs() {
    if child_role().is_none() {
        run_isolated(
            "publish_matching_digest_replaces_file_with_two_fsyncs",
            "publish-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"old content").unwrap();
    let expected = Digest::of(b"old content");

    let before = testkit::fsync_count();
    let published = publish_if_unchanged(&path, &expected, b"new content").unwrap();
    let after = testkit::fsync_count();

    assert_eq!(published, Digest::of(b"new content"));
    assert_eq!(std::fs::read(&path).unwrap(), b"new content");
    assert_eq!(
        after - before,
        2,
        "a successful publish fsyncs the temp file and the parent dir"
    );
    assert_no_temp_file(dir.path(), "file.bin");
}

#[test]
fn publish_stale_digest_conflicts_with_exactly_one_fsync() {
    if child_role().is_none() {
        run_isolated(
            "publish_stale_digest_conflicts_with_exactly_one_fsync",
            "publish-conflict-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"actual content").unwrap();
    let stale = Digest::of(b"something else");

    let before = testkit::fsync_count();
    let err = publish_if_unchanged(&path, &stale, b"new content").unwrap_err();
    let after = testkit::fsync_count();

    expect_conflict(err, &path, stale, Some(Digest::of(b"actual content")));
    assert_eq!(
        after - before,
        1,
        "a conflicting publish fsyncs the temp file only"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"actual content");
    assert_no_temp_file(dir.path(), "file.bin");
}

#[test]
fn publish_stale_digest_conflicts_and_leaves_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"actual content").unwrap();
    let stale = Digest::of(b"something else");

    let err = publish_if_unchanged(&path, &stale, b"new content").unwrap_err();
    let message = err.to_string();
    expect_conflict(err, &path, stale, Some(Digest::of(b"actual content")));

    assert_eq!(std::fs::read(&path).unwrap(), b"actual content");
    assert_no_temp_file(dir.path(), "file.bin");
    let path_str = path.to_str().unwrap();
    let expected_hex = stale.to_string();
    let found_hex = Digest::of(b"actual content").to_string();
    assert!(
        message.contains(path_str),
        "message {message:?} must name the path"
    );
    assert!(
        message.contains(expected_hex.as_str()),
        "message {message:?} must show the expected digest"
    );
    assert!(
        message.contains(found_hex.as_str()),
        "message {message:?} must show the found digest"
    );
}

#[test]
fn publish_missing_file_conflicts_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.bin");
    let expected = Digest::of(b"whatever");

    let err = publish_if_unchanged(&path, &expected, b"new content").unwrap_err();
    let message = err.to_string();
    expect_conflict(err, &path, expected, None);

    let entries: Vec<String> = dir_entry_names(dir.path());
    assert!(entries.is_empty(), "directory must stay empty: {entries:?}");
    let path_str = path.to_str().unwrap();
    let expected_hex = expected.to_string();
    assert!(
        message.contains(path_str),
        "message {message:?} must name the path"
    );
    assert!(
        message.contains(expected_hex.as_str()),
        "message {message:?} must show the expected digest"
    );
}

#[test]
fn publish_missing_file_conflicts_with_zero_fsyncs() {
    if child_role().is_none() {
        run_isolated(
            "publish_missing_file_conflicts_with_zero_fsyncs",
            "publish-missing-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.bin");
    let expected = Digest::of(b"whatever");

    let before = testkit::fsync_count();
    let err = publish_if_unchanged(&path, &expected, b"new content").unwrap_err();
    let after = testkit::fsync_count();

    expect_conflict(err, &path, expected, None);
    assert_eq!(
        after, before,
        "a publish onto a missing file issues no fsync"
    );
    let entries = dir_entry_names(dir.path());
    assert!(entries.is_empty(), "directory must stay empty: {entries:?}");
}

#[test]
fn publish_missing_parent_directory_conflicts_without_creating_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("no/such/dir/file.bin");
    let expected = Digest::of(b"whatever");

    let err = publish_if_unchanged(&path, &expected, b"new content").unwrap_err();

    expect_conflict(err, &path, expected, None);
    assert!(!dir.path().join("no/such/dir").exists());
}

#[cfg(unix)]
#[test]
fn publish_dangling_symlink_conflicts_and_leaves_link_alone() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link.bin");
    let target = dir.path().join("target.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let expected = Digest::of(b"anything");

    let err = publish_if_unchanged(&link, &expected, b"new content").unwrap_err();

    expect_conflict(err, &link, expected, None);
    let file_type = std::fs::symlink_metadata(&link).unwrap().file_type();
    assert!(file_type.is_symlink(), "the link must remain a symlink");
    assert!(!target.exists(), "nothing may be created at the target");
    assert_no_temp_file(dir.path(), "link.bin");
}

#[cfg(unix)]
#[test]
fn publish_carries_over_permission_bits() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    for mode in [0o600u32, 0o750u32] {
        let path = dir.path().join(format!("mode_{mode:o}.bin"));
        std::fs::write(&path, b"old content").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let expected = Digest::of(b"old content");

        publish_if_unchanged(&path, &expected, b"new content").unwrap();

        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            mode,
            "publish must carry the permission bits over"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
    }
}

#[cfg(unix)]
#[test]
fn publish_through_symlink_updates_target_and_keeps_link() {
    let dir = tempfile::tempdir().unwrap();
    let target_dir = dir.path().join("target");
    std::fs::create_dir(&target_dir).unwrap();
    let target = target_dir.join("real.bin");
    std::fs::write(&target, b"old content").unwrap();
    let link = dir.path().join("link.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let expected = Digest::of(b"old content");

    publish_if_unchanged(&link, &expected, b"new content").unwrap();

    let file_type = std::fs::symlink_metadata(&link).unwrap().file_type();
    assert!(file_type.is_symlink(), "the link must remain a symlink");
    assert_eq!(std::fs::read(&target).unwrap(), b"new content");
    assert_no_temp_file(dir.path(), "link.bin");
    assert_no_temp_file(&target_dir, "real.bin");
}

#[test]
fn publish_after_unlocked_write_conflicts_with_new_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"first").unwrap();
    let (_, digest) = read_with_digest(&path).unwrap();
    std::fs::write(&path, b"unlocked writer bytes").unwrap();

    let err = publish_if_unchanged(&path, &digest, b"mine").unwrap_err();

    expect_conflict(
        err,
        &path,
        digest,
        Some(Digest::of(b"unlocked writer bytes")),
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"unlocked writer bytes");
}

#[test]
fn publish_directory_returns_io_error_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adir");
    std::fs::create_dir(&path).unwrap();
    let expected = Digest::of(b"anything");

    let result = publish_if_unchanged(&path, &expected, b"new content");
    match result {
        Err(CasErr::Io(_)) => {}
        other => panic!("expected Err(CasErr::Io(_)), got {other:?}"),
    }

    assert!(path.is_dir(), "the directory must remain");
    let entries = dir_entry_names(dir.path());
    assert_eq!(
        entries,
        vec!["adir".to_string()],
        "directory must hold the directory and nothing else: {entries:?}"
    );
}

/// The path inside a `CasErr::Io`, or a panic showing what came back.
fn expect_io_path<T: std::fmt::Debug>(result: Result<T, CasErr>) -> std::path::PathBuf {
    match result {
        Err(CasErr::Io(AtomicErr::Io { path, .. })) => path,
        other => panic!("expected Err(CasErr::Io(AtomicErr::Io {{ .. }})), got {other:?}"),
    }
}

#[test]
fn publish_resolution_failure_reports_the_path_as_passed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("plain.bin");
    std::fs::write(&file, b"plain").unwrap();
    // A regular file used as a directory component fails resolution with an
    // error other than a missing file.
    let path = file.join("child.bin");
    let expected = Digest::of(b"anything");

    let got = expect_io_path(publish_if_unchanged(&path, &expected, b"new content"));

    assert_eq!(
        got, path,
        "a resolution failure must report the path as passed"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"plain");
    assert_eq!(dir_entry_names(dir.path()), vec!["plain.bin".to_string()]);
}

#[cfg(unix)]
#[test]
fn publish_failure_after_resolution_reports_the_resolved_path() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("adir");
    let link = dir.path().join("link");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let resolved = std::fs::canonicalize(&target).unwrap();
    let expected = Digest::of(b"anything");

    // The link resolves to a directory, so the read of the resolved file is
    // the step that fails.
    let got = expect_io_path(publish_if_unchanged(&link, &expected, b"new content"));

    assert_eq!(
        got, resolved,
        "a failure after resolution must report the resolved path"
    );
    assert_ne!(
        got, link,
        "the resolved path differs from the path as passed"
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link must remain a link"
    );
    assert_no_temp_file(dir.path(), "adir");
}

#[test]
fn remove_matching_digest_removes_file_with_one_fsync() {
    if child_role().is_none() {
        run_isolated(
            "remove_matching_digest_removes_file_with_one_fsync",
            "remove-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"old content").unwrap();
    let expected = Digest::of(b"old content");

    let before = testkit::fsync_count();
    remove_if_unchanged(&path, &expected).unwrap();
    let after = testkit::fsync_count();

    assert!(!path.exists());
    assert_eq!(
        after - before,
        1,
        "a successful remove fsyncs the parent dir once"
    );
}

#[test]
fn remove_stale_digest_conflicts_and_leaves_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"actual content").unwrap();
    let stale = Digest::of(b"something else");

    let err = remove_if_unchanged(&path, &stale).unwrap_err();

    expect_conflict(err, &path, stale, Some(Digest::of(b"actual content")));
    assert_eq!(std::fs::read(&path).unwrap(), b"actual content");
}

#[test]
fn remove_stale_digest_conflicts_with_zero_fsyncs() {
    if child_role().is_none() {
        run_isolated(
            "remove_stale_digest_conflicts_with_zero_fsyncs",
            "remove-conflict-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"actual content").unwrap();
    let stale = Digest::of(b"something else");

    let before = testkit::fsync_count();
    let err = remove_if_unchanged(&path, &stale).unwrap_err();
    let after = testkit::fsync_count();

    expect_conflict(err, &path, stale, Some(Digest::of(b"actual content")));
    assert_eq!(after, before, "a conflicting remove issues no fsync");
    assert_eq!(std::fs::read(&path).unwrap(), b"actual content");
    let entries = dir_entry_names(dir.path());
    assert_eq!(
        entries,
        vec!["file.bin".to_string()],
        "directory must hold the file and nothing else: {entries:?}"
    );
}

#[test]
fn remove_missing_file_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.bin");
    let expected = Digest::of(b"whatever");

    let err = remove_if_unchanged(&path, &expected).unwrap_err();

    expect_conflict(err, &path, expected, None);
}

#[test]
fn remove_missing_file_conflicts_with_zero_fsyncs() {
    if child_role().is_none() {
        run_isolated(
            "remove_missing_file_conflicts_with_zero_fsyncs",
            "remove-missing-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent.bin");
    let expected = Digest::of(b"whatever");

    let before = testkit::fsync_count();
    let err = remove_if_unchanged(&path, &expected).unwrap_err();
    let after = testkit::fsync_count();

    expect_conflict(err, &path, expected, None);
    assert_eq!(after, before, "a remove of a missing file issues no fsync");
    let entries = dir_entry_names(dir.path());
    assert!(entries.is_empty(), "directory must stay empty: {entries:?}");
}

#[cfg(unix)]
#[test]
fn remove_through_symlink_removes_link_and_keeps_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.bin");
    std::fs::write(&target, b"target content").unwrap();
    let link = dir.path().join("link.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    remove_if_unchanged(&link, &Digest::of(b"target content")).unwrap();

    let err = std::fs::symlink_metadata(&link).unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "the link must be removed, not left dangling"
    );
    assert!(target.exists(), "the target must remain");
    assert_eq!(std::fs::read(&target).unwrap(), b"target content");
}

#[cfg(unix)]
#[test]
fn remove_dangling_symlink_conflicts_and_leaves_link_alone() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link.bin");
    let target = dir.path().join("target.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let expected = Digest::of(b"anything");

    let err = remove_if_unchanged(&link, &expected).unwrap_err();

    expect_conflict(err, &link, expected, None);
    let file_type = std::fs::symlink_metadata(&link).unwrap().file_type();
    assert!(file_type.is_symlink(), "the link must remain a symlink");
    let err = std::fs::symlink_metadata(&target).unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "nothing may exist at the target"
    );
}

#[test]
fn remove_directory_returns_io_error_and_leaves_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adir");
    std::fs::create_dir(&path).unwrap();
    let expected = Digest::of(b"anything");

    let result = remove_if_unchanged(&path, &expected);
    match result {
        Err(CasErr::Io(_)) => {}
        other => panic!("expected Err(CasErr::Io(_)), got {other:?}"),
    }

    assert!(path.is_dir(), "the directory must remain");
}

//! Integration tests for `create_exclusive`: a file that must not already
//! exist, published only when it is complete.

mod support;

use std::io::ErrorKind;
use std::path::Path;

use support::{child_role, run_isolated};
use vault_disk::atomic::{AtomicErr, testkit};
use vault_disk::{CreateErr, Digest, create_exclusive};

/// Assert that no entry in `dir` is a temp sibling of `file_name`, i.e. no
/// name starting with `.<file_name>.tmp.`.
fn assert_no_temp_file(dir: &Path, file_name: &str) {
    let prefix = format!(".{file_name}.tmp.");
    let leftovers: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

/// Assert that `err` is a `CreateErr::AlreadyExists` carrying the path
/// exactly as passed.
fn expect_already_exists(err: CreateErr, path: &Path) {
    match err {
        CreateErr::AlreadyExists { path: got } => {
            assert_eq!(
                got,
                path.to_path_buf(),
                "error must carry the path as passed"
            );
        }
        other => panic!("expected CreateErr::AlreadyExists, got {other:?}"),
    }
}

#[test]
fn create_err_implements_std_error() {
    fn assert_error<T: std::error::Error + 'static>() {}
    assert_error::<CreateErr>();
}

#[test]
fn create_exclusive_new_path_creates_parents_two_fsyncs_no_temp() {
    if child_role().is_none() {
        run_isolated(
            "create_exclusive_new_path_creates_parents_two_fsyncs_no_temp",
            "create-count",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b/c/file.bin");
    let bytes = b"the bytes";

    let before = testkit::fsync_count();
    let digest = create_exclusive(&path, bytes).unwrap();
    let after = testkit::fsync_count();

    assert_eq!(digest, Digest::of(bytes));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        after - before,
        2,
        "a successful create fsyncs the temp file and the parent dir"
    );
    assert_no_temp_file(dir.path().join("a/b/c").as_path(), "file.bin");
}

#[cfg(unix)]
#[test]
fn create_exclusive_file_gets_default_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mode.bin");
    let reference = dir.path().join("reference.bin");
    std::fs::write(&reference, b"reference").unwrap();

    create_exclusive(&path, b"new file").unwrap();

    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode(),
        std::fs::metadata(&reference).unwrap().permissions().mode(),
        "created file must get the process default permissions"
    );
}

#[test]
fn create_exclusive_existing_file_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"existing content").unwrap();

    let err = create_exclusive(&path, b"new bytes").unwrap_err();
    let message = err.to_string();
    expect_already_exists(err, &path);

    assert_eq!(std::fs::read(&path).unwrap(), b"existing content");
    assert_no_temp_file(dir.path(), "file.bin");
    let path_str = path.to_str().unwrap();
    assert!(
        message.contains(path_str),
        "message {message:?} must name the path"
    );
}

#[test]
fn create_exclusive_existing_directory_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adir");
    std::fs::create_dir(&path).unwrap();
    let inside = path.join("keep.bin");
    std::fs::write(&inside, b"kept").unwrap();

    let err = create_exclusive(&path, b"bytes").unwrap_err();
    expect_already_exists(err, &path);

    assert!(path.is_dir(), "the directory must remain a directory");
    assert_eq!(std::fs::read(&inside).unwrap(), b"kept");
    assert_no_temp_file(dir.path(), "adir");
}

#[cfg(unix)]
#[test]
fn create_exclusive_symlink_to_file_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.bin");
    std::fs::write(&target, b"target bytes").unwrap();
    let link = dir.path().join("link.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let err = create_exclusive(&link, b"new bytes").unwrap_err();
    expect_already_exists(err, &link);

    let file_type = std::fs::symlink_metadata(&link).unwrap().file_type();
    assert!(file_type.is_symlink(), "the link must remain a symlink");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        target,
        "the link must point at the same target"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"target bytes");
    assert_no_temp_file(dir.path(), "link.bin");
}

#[cfg(unix)]
#[test]
fn create_exclusive_dangling_symlink_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("missing-target.bin");
    let link = dir.path().join("link.bin");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let link_text = std::fs::read_link(&link).unwrap();

    let err = create_exclusive(&link, b"new bytes").unwrap_err();
    expect_already_exists(err, &link);

    let file_type = std::fs::symlink_metadata(&link).unwrap().file_type();
    assert!(file_type.is_symlink(), "the link must remain a symlink");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        link_text,
        "the link text must be unchanged"
    );
    assert!(!target.exists(), "nothing may be created at the target");
    assert_no_temp_file(dir.path(), "link.bin");
}

#[test]
fn create_exclusive_parent_is_file_gives_io() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"i am a file").unwrap();
    let path = blocker.join("file.bin");

    let err = create_exclusive(&path, b"bytes").unwrap_err();
    let message = err.to_string();
    let CreateErr::Io(AtomicErr::Io { source, .. }) = err else {
        panic!("expected CreateErr::Io, got {message:?}");
    };

    // std classifies "create_dir_all on a name that exists as a file" as
    // AlreadyExists at the io level; only the publish link call may produce
    // CreateErr::AlreadyExists, and parent creation always maps to Io.
    assert_eq!(source.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&blocker).unwrap(), b"i am a file");
    let blocker_str = blocker.to_str().unwrap();
    assert!(
        message.contains(blocker_str),
        "message {message:?} must name the path"
    );
}

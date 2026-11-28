//! Durable operations on bare relative file names: a path with no directory
//! component, such as `a.bin`, written, created, and removed in the
//! process's current directory. The working directory and the fsync
//! counter are both process-wide, so the assertions run in a child process
//! whose working directory is a fresh temp directory and which runs
//! exactly one test.

mod support;

use std::io::ErrorKind;
use std::path::Path;

use support::{assert_child_passed, child_command, child_role};

/// The working directory the child process runs in, set by the parent.
const BARE_NAMES_DIR_ENV: &str = "VAULT_DISK_TEST_BARE_NAMES_DIR";

#[test]
fn durable_operations_succeed_on_bare_names() {
    if child_role().is_none() {
        let dir = tempfile::tempdir().unwrap();
        let output = child_command("durable_operations_succeed_on_bare_names", "bare-names")
            .current_dir(dir.path())
            .env(BARE_NAMES_DIR_ENV, dir.path())
            .output()
            .expect("failed to spawn child test process");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_child_passed(&output.status, &format!("{stdout}\n{stderr}"));
        return;
    }

    let dir_name = std::env::var_os(BARE_NAMES_DIR_ENV)
        .expect("the parent sets the child's working directory");
    let dir = Path::new(&dir_name);
    assert_eq!(
        std::env::current_dir().unwrap().canonicalize().unwrap(),
        dir.canonicalize().unwrap(),
        "the child must run inside the parent's temp directory"
    );

    let before = vault_disk::atomic::testkit::fsync_count();
    vault_disk::atomic::write_bytes_atomically(Path::new("a.bin"), b"alpha bytes").unwrap();
    assert_eq!(std::fs::read("a.bin").unwrap(), b"alpha bytes");
    let after_write = vault_disk::atomic::testkit::fsync_count();
    assert_eq!(
        after_write - before,
        2,
        "durable write fsyncs the temp file and the current dir"
    );

    let digest = vault_disk::create_exclusive(Path::new("b.bin"), b"beta bytes").unwrap();
    assert_eq!(digest, vault_disk::Digest::of(b"beta bytes"));
    assert_eq!(std::fs::read("b.bin").unwrap(), b"beta bytes");
    let after_create = vault_disk::atomic::testkit::fsync_count();
    assert_eq!(
        after_create - after_write,
        2,
        "exclusive create fsyncs the temp file and the current dir"
    );

    vault_disk::remove_if_unchanged(Path::new("b.bin"), &digest).unwrap();
    let err = std::fs::symlink_metadata("b.bin").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
    let after_remove = vault_disk::atomic::testkit::fsync_count();
    assert_eq!(
        after_remove - after_create,
        1,
        "removal fsyncs the current dir once"
    );

    let leftovers: Vec<String> = std::fs::read_dir(".")
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.starts_with('.') && name.contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

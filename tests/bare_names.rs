//! Operations on bare relative file names: a path with no directory
//! component, such as `a.bin`, written, created, removed, appended,
//! published, linked, locked, and swept in the process's current directory.
//! The lock test covers `PathLock` on a bare relative lock name,
//! including that a held guard excludes a second acquirer of the same
//! name. It also covers exclusion when the same lock file is named
//! with a `./` prefix and by its absolute path. The sweep test covers
//! the temp-sibling sweep of a bare name, including the age rule, the
//! stem prefix rule, and the no-parent paths; the other tests cover
//! the durable operations plus the remaining file operations on bare
//! names. The working directory and the fsync counter are both
//! process-wide, so the assertions run in a child process whose
//! working directory is a fresh temp directory and which runs exactly
//! one test.

mod support;

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use support::{assert_child_passed, child_command, child_role, dir_entry_names};

/// The working directory the child process runs in, set by the parent.
const BARE_NAMES_DIR_ENV: &str = "VAULT_DISK_TEST_BARE_NAMES_DIR";

/// Run `test_name` in a child process whose working directory is a fresh
/// temp directory, announced to the child through `BARE_NAMES_DIR_ENV`.
/// Fails with the child's output unless it passes exactly one test.
fn run_in_fresh_dir(test_name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let output = child_command(test_name, "bare-names")
        .current_dir(dir.path())
        .env(BARE_NAMES_DIR_ENV, dir.path())
        .output()
        .expect("failed to spawn child test process");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_child_passed(&output.status, &format!("{stdout}\n{stderr}"));
}

/// Verify that this child process runs inside the temp directory the parent
/// created for it.
fn assert_child_runs_in_the_parent_dir() {
    let dir_name = std::env::var_os(BARE_NAMES_DIR_ENV)
        .expect("the parent sets the child's working directory");
    let dir = Path::new(&dir_name);
    assert_eq!(
        std::env::current_dir().unwrap().canonicalize().unwrap(),
        dir.canonicalize().unwrap(),
        "the child must run inside the parent's temp directory"
    );
}

/// Verify that no entry of the current directory has a temp name: a name
/// that starts with `.` and contains `.tmp.`.
fn assert_no_temp_leftovers() {
    let leftovers: Vec<String> = dir_entry_names(Path::new("."))
        .into_iter()
        .filter(|name| name.starts_with('.') && name.contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

/// Verify that `name` exists as a regular file in this process's working
/// directory.
fn assert_regular_file_in_working_dir(name: &str) {
    let path = std::env::current_dir().unwrap().join(name);
    let meta = std::fs::symlink_metadata(&path)
        .unwrap_or_else(|err| panic!("{name} must exist in the working directory: {err}"));
    assert!(
        meta.file_type().is_file(),
        "{name} must be a regular file in the working directory"
    );
}

#[test]
fn durable_operations_succeed_on_bare_names() {
    if child_role().is_none() {
        run_in_fresh_dir("durable_operations_succeed_on_bare_names");
        return;
    }
    assert_child_runs_in_the_parent_dir();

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

    assert_no_temp_leftovers();
}

#[test]
fn sweep_removes_stale_temp_siblings_of_a_bare_name() {
    if child_role().is_none() {
        run_in_fresh_dir("sweep_removes_stale_temp_siblings_of_a_bare_name");
        return;
    }
    assert_child_runs_in_the_parent_dir();

    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    let pid = std::process::id();
    let f_tmp = format!(".f.bin.tmp.{pid}.{NONCE}");
    assert!(
        vault_disk::atomic::is_orphan_temp_name(&f_tmp),
        "the sweep test temp name must be an accepted temp name: {f_tmp}"
    );
    let g_tmp = format!(".g.bin.tmp.{pid}.{NONCE}");
    std::fs::write(&f_tmp, b"stale f").unwrap();
    std::fs::write(&g_tmp, b"stale g").unwrap();

    let removed = vault_disk::atomic::sweep_stale_temp_siblings(
        Path::new("f.bin"),
        Duration::from_secs(3600),
    );
    assert_eq!(removed, 0, "a fresh sibling must not be swept");
    assert!(
        Path::new(&f_tmp).exists(),
        "the fresh sibling must still exist"
    );

    let removed = vault_disk::atomic::sweep_stale_temp_siblings(Path::new("f.bin"), Duration::ZERO);
    assert_eq!(
        removed, 1,
        "the stale sibling of the bare name must be swept"
    );
    assert!(
        !Path::new(&f_tmp).exists(),
        "the swept sibling must be gone"
    );
    assert!(
        Path::new(&g_tmp).exists(),
        "a temp-shaped file with a different stem must survive"
    );

    assert_eq!(
        vault_disk::atomic::sweep_stale_temp_siblings(Path::new("/"), Duration::ZERO),
        0,
        "the root has no parent to sweep"
    );
    assert_eq!(
        vault_disk::atomic::sweep_stale_temp_siblings(Path::new(""), Duration::ZERO),
        0,
        "the empty path has no parent to sweep"
    );
}

#[test]
fn more_operations_succeed_on_bare_names() {
    if child_role().is_none() {
        run_in_fresh_dir("more_operations_succeed_on_bare_names");
        return;
    }
    assert_child_runs_in_the_parent_dir();

    assert!(!Path::new("log.jsonl").exists());
    vault_disk::atomic::append_record_bytes(Path::new("log.jsonl"), b"record one\n").unwrap();
    assert_eq!(std::fs::read("log.jsonl").unwrap(), b"record one\n");

    let value = serde_json::json!({ "a": 1, "b": "two" });
    vault_disk::atomic::write_temp_then_rename(Path::new("cfg.json"), &value).unwrap();
    let text = std::fs::read_to_string("cfg.json").unwrap();
    assert!(
        text.ends_with('\n'),
        "the JSON file must end with a newline"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        value
    );

    let tool_bytes = b"#!fake\nrun\n";
    vault_disk::atomic::write_executable_bytes_atomically(Path::new("tool"), tool_bytes).unwrap();
    assert_eq!(std::fs::read("tool").unwrap(), tool_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata("tool").unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    vault_disk::atomic::link_executable_atomically(Path::new("tool"), Path::new("tool_link"))
        .unwrap();
    assert_eq!(std::fs::read("tool_link").unwrap(), tool_bytes);

    let original = b"publish me\n";
    std::fs::write("pub.json", original).unwrap();
    let expected = vault_disk::Digest::of(original);
    let updated = b"published\n";
    let digest =
        vault_disk::publish_if_unchanged(Path::new("pub.json"), &expected, updated).unwrap();
    assert_eq!(digest, vault_disk::Digest::of(updated));
    assert_eq!(std::fs::read("pub.json").unwrap(), updated);

    assert_no_temp_leftovers();
}

#[test]
fn path_lock_succeeds_on_bare_lock_names() {
    if child_role().is_none() {
        run_in_fresh_dir("path_lock_succeeds_on_bare_lock_names");
        return;
    }
    assert_child_runs_in_the_parent_dir();

    let guard = vault_disk::lock::PathLock::acquire(Path::new("first.lock"))
        .expect("acquire on a bare relative lock name must succeed");
    assert_regular_file_in_working_dir("first.lock");
    match vault_disk::lock::PathLock::try_acquire(Path::new("first.lock")) {
        Err(err) => panic!("try_acquire on a held bare lock name must not error: {err}"),
        Ok(Some(_)) => {
            panic!("a held bare lock name must exclude a second acquirer of the same name")
        }
        Ok(None) => {}
    }
    match vault_disk::lock::PathLock::try_acquire(Path::new("./first.lock")) {
        Err(err) => {
            panic!("try_acquire on ./first.lock while the bare name is held must not error: {err}")
        }
        Ok(Some(_)) => {
            panic!(
                "a held bare lock name must exclude an acquirer naming the same file as ./first.lock"
            )
        }
        Ok(None) => {}
    }
    match vault_disk::lock::PathLock::try_acquire(
        &std::env::current_dir().unwrap().join("first.lock"),
    ) {
        Err(err) => {
            panic!(
                "try_acquire on the absolute path of a held bare lock name must not error: {err}"
            )
        }
        Ok(Some(_)) => {
            panic!(
                "a held bare lock name must exclude an acquirer naming the same file by its absolute path"
            )
        }
        Ok(None) => {}
    }
    drop(guard);
    let reacquired = match vault_disk::lock::PathLock::try_acquire(Path::new("first.lock")) {
        Err(err) => panic!("try_acquire after the guard drops must not error: {err}"),
        Ok(None) => panic!("a bare lock name must be acquirable after the guard drops"),
        Ok(Some(guard)) => guard,
    };
    drop(reacquired);

    let second = match vault_disk::lock::PathLock::try_acquire(Path::new("second.lock")) {
        Err(err) => panic!("try_acquire on a bare relative lock name must not error: {err}"),
        Ok(None) => panic!("try_acquire on an uncontended bare lock name must return Some"),
        Ok(Some(guard)) => guard,
    };
    assert_regular_file_in_working_dir("second.lock");
    drop(second);
}

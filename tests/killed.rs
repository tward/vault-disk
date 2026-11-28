//! Kill-mid-operation coverage. A child process arms one failpoint stage,
//! starts a publish or an exclusive create, and the parent kills the child
//! with SIGKILL while it blocks at the stage; the parent then asserts what
//! the filesystem looks like.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

const DEST_ENV: &str = "VAULT_DISK_TEST_KILLED_DEST";
const MARKER_ENV: &str = "VAULT_DISK_TEST_KILLED_MARKER";

/// Two 32 KiB payloads that differ in every byte.
fn payloads() -> (Vec<u8>, Vec<u8>) {
    let old: Vec<u8> = (0..32 * 1024).map(|i| (i % 251) as u8).collect();
    let new: Vec<u8> = old.iter().map(|byte| byte.wrapping_add(1)).collect();
    (old, new)
}

fn read_all(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("read the destination")
}

/// All the entries in the destination's directory, by name.
fn dest_dir_entries(dest: &Path) -> Vec<String> {
    std::fs::read_dir(dest.parent().expect("destination parent"))
        .expect("read the destination directory")
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Assert that the destination's directory holds exactly one entry besides
/// the destination itself (or exactly one entry when the destination must
/// not exist), that it is an orphan temp file, and that a zero-age sweep
/// removes it while leaving everything else as described.
fn assert_single_orphan_then_sweep(dest: &Path, must_survive: Option<&str>) {
    let entries = dest_dir_entries(dest);
    let file_name = dest
        .file_name()
        .expect("destination file name")
        .to_string_lossy()
        .into_owned();
    let prefix = format!(".{file_name}.tmp.");
    let orphans: Vec<&String> = entries
        .iter()
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert_eq!(
        orphans.len(),
        1,
        "expected exactly one orphan temp file in the destination directory: {entries:?}"
    );
    let expected_total = 1 + usize::from(must_survive.is_some());
    assert_eq!(
        entries.len(),
        expected_total,
        "unexpected entries in the destination directory: {entries:?}"
    );
    let orphan = orphans[0].clone();
    assert!(
        vault_disk::atomic::is_orphan_temp_name(&orphan),
        "orphan temp name {orphan} is not recognized"
    );
    let swept = vault_disk::atomic::sweep_stale_temp_siblings(dest, Duration::ZERO);
    assert_eq!(
        swept, 1,
        "the zero-age sweep removed {swept} files, expected 1"
    );
    let after = dest_dir_entries(dest);
    assert!(
        after.iter().all(|name| name != &orphan),
        "the orphan survived the sweep: {after:?}"
    );
    match must_survive {
        Some(name) => assert!(
            after.iter().any(|entry| entry == name),
            "the destination is missing after the sweep: {after:?}"
        ),
        None => assert!(
            after.is_empty(),
            "the destination directory must be empty after the sweep: {after:?}"
        ),
    }
}

/// The parent side of a kill test: the starting state, the spawned child.
/// `child` is declared before the temp directory field so that, on every
/// drop path (including unwinding from a panic in the parent), the child is
/// killed and reaped before the directory is removed.
struct ParentRun {
    child: support::TestChild,
    dest: PathBuf,
    marker: PathBuf,
    _dir: tempfile::TempDir,
}

/// Build the starting state and spawn the child. With `Some(bytes)` the
/// destination exists and holds those bytes; with `None` it must not exist.
fn start_parent(test_name: &str, dest_bytes: Option<&[u8]>) -> ParentRun {
    let dir = tempfile::tempdir().expect("create a temp dir");
    let dest = dir.path().join("dest/file.bin");
    if let Some(bytes) = dest_bytes {
        std::fs::create_dir_all(dest.parent().expect("destination parent"))
            .expect("create the destination directory");
        std::fs::write(&dest, bytes).expect("write the starting destination");
    }
    // The marker lives outside the destination's directory, so a directory
    // listing of it contains only what the operation left.
    let marker = dir.path().join("marker");
    let mut command = support::child_command(test_name, "child");
    command.env(DEST_ENV, &dest).env(MARKER_ENV, &marker);
    let child = support::TestChild::spawn_from(command).expect("spawn the child");
    ParentRun {
        child,
        dest,
        marker,
        _dir: dir,
    }
}

/// The child side: arm `stage`, then run the operation. The call must never
/// return; if it does, the child panics and the parent sees an early exit.
fn run_child(stage: vault_disk::failpoint::Stage, operation: impl FnOnce(&Path)) -> ! {
    let dest = PathBuf::from(std::env::var(DEST_ENV).expect("destination path from the parent"));
    let marker = PathBuf::from(std::env::var(MARKER_ENV).expect("marker path from the parent"));
    vault_disk::failpoint::arm(stage, &marker);
    operation(&dest);
    panic!("the operation returned although its failpoint stage was armed");
}

#[test]
fn carried_publish_killed_before_rename() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::ReplaceBeforeRename, |dest| {
            let (_, new) = payloads();
            vault_disk::atomic::write_bytes_atomically(dest, &new)
                .expect("the carried publish must reach its failpoint stage");
        });
    }
    let (old, _) = payloads();
    let mut run = start_parent("carried_publish_killed_before_rename", Some(&old));
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert_eq!(
        read_all(&run.dest),
        old,
        "killing the publish before the rename must leave the old bytes"
    );
}

#[test]
fn publish_killed_after_temp_written() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::PublishTempWritten, |dest| {
            let (_, new) = payloads();
            let expected = vault_disk::Digest::of(&read_all(dest));
            vault_disk::publish_if_unchanged(dest, &expected, &new)
                .expect("the publish must reach its failpoint stage");
        });
    }
    let (old, _) = payloads();
    let mut run = start_parent("publish_killed_after_temp_written", Some(&old));
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert_eq!(
        read_all(&run.dest),
        old,
        "the destination must still hold the old bytes"
    );
    assert_single_orphan_then_sweep(&run.dest, Some("file.bin"));
    assert_eq!(
        read_all(&run.dest),
        old,
        "the destination must still hold the old bytes after the sweep"
    );
}

#[test]
fn publish_killed_after_temp_synced() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::PublishTempSynced, |dest| {
            let (_, new) = payloads();
            let expected = vault_disk::Digest::of(&read_all(dest));
            vault_disk::publish_if_unchanged(dest, &expected, &new)
                .expect("the publish must reach its failpoint stage");
        });
    }
    let (old, _) = payloads();
    let mut run = start_parent("publish_killed_after_temp_synced", Some(&old));
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert_eq!(
        read_all(&run.dest),
        old,
        "the destination must still hold the old bytes"
    );
    assert_single_orphan_then_sweep(&run.dest, Some("file.bin"));
    assert_eq!(
        read_all(&run.dest),
        old,
        "the destination must still hold the old bytes after the sweep"
    );
}

#[test]
fn publish_killed_after_rename() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::PublishRenamed, |dest| {
            let (_, new) = payloads();
            let expected = vault_disk::Digest::of(&read_all(dest));
            vault_disk::publish_if_unchanged(dest, &expected, &new)
                .expect("the publish must reach its failpoint stage");
        });
    }
    let (old, new) = payloads();
    let mut run = start_parent("publish_killed_after_rename", Some(&old));
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert_eq!(
        read_all(&run.dest),
        new,
        "the destination must hold the new bytes in full"
    );
    let entries = dest_dir_entries(&run.dest);
    assert_eq!(
        entries,
        vec!["file.bin".to_string()],
        "no temp file may remain after the rename: {entries:?}"
    );
}

#[test]
fn create_killed_after_temp_synced() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::CreateTempSynced, |dest| {
            let (_, new) = payloads();
            vault_disk::create_exclusive(dest, &new)
                .expect("the create must reach its failpoint stage");
        });
    }
    let mut run = start_parent("create_killed_after_temp_synced", None);
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert!(!run.dest.exists(), "the destination must not exist yet");
    assert_single_orphan_then_sweep(&run.dest, None);
    assert!(
        !run.dest.exists(),
        "the destination must not exist after the sweep"
    );
}

#[test]
fn create_killed_after_published() {
    if let Some(role) = support::child_role() {
        assert_eq!(role, "child");
        run_child(vault_disk::failpoint::Stage::CreatePublished, |dest| {
            let (_, new) = payloads();
            vault_disk::create_exclusive(dest, &new)
                .expect("the create must reach its failpoint stage");
        });
    }
    let (_, new) = payloads();
    let mut run = start_parent("create_killed_after_published", None);
    support::wait_for_marker(&mut run.child, &run.marker);
    support::kill_and_reap(&mut run.child);
    assert_eq!(
        read_all(&run.dest),
        new,
        "the destination must hold the bytes in full"
    );
    assert_single_orphan_then_sweep(&run.dest, Some("file.bin"));
    assert_eq!(
        read_all(&run.dest),
        new,
        "the destination must hold the bytes in full after the sweep"
    );
}

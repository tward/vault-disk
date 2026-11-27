//! fsync-class checks that need a process where nothing else can issue an
//! fsync: the fsync counter is process-wide, so the assertions run in a
//! child process that executes only this test.

mod support;

use support::{child_role, run_isolated};

#[test]
fn durable_and_cache_replacements_keep_fsync_classes() {
    if child_role().is_none() {
        run_isolated(
            "durable_and_cache_replacements_keep_fsync_classes",
            "assert-fsync-classes",
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let before = vault_disk::atomic::testkit::fsync_count();
    vault_disk::atomic::write_temp_then_rename(
        &dir.path().join("durable.json"),
        &serde_json::json!({ "a": 1 }),
    )
    .unwrap();
    let durable = vault_disk::atomic::testkit::fsync_count();
    vault_disk::atomic::write_temp_then_rename_cache(
        &dir.path().join("cache.json"),
        &serde_json::json!({ "a": 1 }),
    )
    .unwrap();
    let after = vault_disk::atomic::testkit::fsync_count();

    assert_eq!(
        durable - before,
        2,
        "durable write fsyncs the temp file and the parent dir"
    );
    assert_eq!(after - durable, 0, "cache write skips both fsyncs");
}

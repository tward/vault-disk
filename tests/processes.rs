//! Cross-process coverage: the contending parties are real processes, not
//! threads. Each multi-process test re-executes the current test binary,
//! filtered to itself, once per child role, and the parent process asserts
//! on the filesystem and on each child's result.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use vault_disk::lock::PathLock;

const CONFLICT_FILE_ENV: &str = "VAULT_DISK_TEST_CONFLICT_FILE";
const COUNTER_FILE_ENV: &str = "VAULT_DISK_TEST_COUNTER_FILE";
const COUNTER_LOCK_ENV: &str = "VAULT_DISK_TEST_COUNTER_LOCK";
const CREATE_TARGET_ENV: &str = "VAULT_DISK_TEST_CREATE_TARGET";
const CREATE_RESULT_ENV: &str = "VAULT_DISK_TEST_CREATE_RESULT";
const CREATE_FILL_ENV: &str = "VAULT_DISK_TEST_CREATE_FILL";
const HOLDER_LOCK_ENV: &str = "VAULT_DISK_TEST_HOLDER_LOCK";
const HOLDER_MARKER_ENV: &str = "VAULT_DISK_TEST_HOLDER_MARKER";
const PUBLISH_FILE_ENV: &str = "VAULT_DISK_TEST_PUBLISH_FILE";
const PUBLISH_STOP_ENV: &str = "VAULT_DISK_TEST_PUBLISH_STOP";
const PUBLISH_READY_ENV: &str = "VAULT_DISK_TEST_PUBLISH_READY";
const READY_ENV: &str = "VAULT_DISK_TEST_PROCESSES_READY";
const GO_ENV: &str = "VAULT_DISK_TEST_PROCESSES_GO";

/// A deadline that bounds a child that would otherwise hang. It only
/// bounds a failing run; a healthy child exits far sooner.
const CHILD_EXIT_DEADLINE: Duration = Duration::from_secs(60);

/// Judgment values, not derived: enough processes and rounds for the
/// workers to contend on the lock, few enough to keep the run short.
const COUNTER_WORKERS: u64 = 4;
const COUNTER_ROUNDS: u64 = 25;

#[test]
fn lock_guarded_counter_keeps_every_update() {
    let test_name = "lock_guarded_counter_keeps_every_update";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "worker");
        counter_child();
        return;
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let counter = dir.path().join("counter");
    std::fs::write(&counter, "0").expect("write the starting counter");
    // The lock is a different file from the counter: the lock file is
    // never the file being published.
    let lock = dir.path().join("counter.lock");
    let go = dir.path().join("go");
    let ready: Vec<PathBuf> = (0..COUNTER_WORKERS)
        .map(|worker| dir.path().join(format!("ready-{worker}")))
        .collect();
    let mut children = Vec::new();
    for worker in 0..COUNTER_WORKERS {
        let mut command = support::child_command(test_name, "worker");
        command
            .env(COUNTER_FILE_ENV, &counter)
            .env(COUNTER_LOCK_ENV, &lock)
            .env(READY_ENV, &ready[worker as usize])
            .env(GO_ENV, &go);
        children.push(support::TestChild::spawn_from(command).expect("spawn the counter worker"));
    }
    let ready_paths: Vec<&Path> = ready.iter().map(PathBuf::as_path).collect();
    support::wait_for_ready_and_open_gate(&ready_paths, &go, &mut children);
    for child in &mut children {
        let status = support::wait_for_exit(child, CHILD_EXIT_DEADLINE);
        let output = child.drained_output();
        support::assert_child_passed(&status, &output);
    }
    let value: u64 = std::fs::read_to_string(&counter)
        .expect("read the final counter")
        .parse()
        .expect("the counter holds a decimal number");
    assert_eq!(
        value,
        COUNTER_WORKERS * COUNTER_ROUNDS,
        "a lock-guarded read-modify-write must not lose an update"
    );
}

/// Child side of the counter test: run `COUNTER_ROUNDS` rounds of a
/// lock-guarded read-modify-write. Any error, whether a lock error, an I/O
/// error, or a `Conflict`, panics the child, so a conflict in any round
/// fails the test.
fn counter_child() {
    let counter =
        PathBuf::from(std::env::var(COUNTER_FILE_ENV).expect("the counter path from the parent"));
    let lock =
        PathBuf::from(std::env::var(COUNTER_LOCK_ENV).expect("the lock path from the parent"));
    let ready = PathBuf::from(std::env::var(READY_ENV).expect("the ready file from the parent"));
    let go = PathBuf::from(std::env::var(GO_ENV).expect("the go file from the parent"));
    support::pass_gate(&ready, &go);
    for _round in 0..COUNTER_ROUNDS {
        // The guard is held for the whole round and drops at its end, before
        // the next acquire.
        let _guard = PathLock::acquire(&lock).expect("acquire the counter lock");
        let (bytes, digest) =
            vault_disk::read_with_digest(&counter).expect("read the counter with its digest");
        let value: u64 = std::str::from_utf8(&bytes)
            .expect("the counter holds a decimal number")
            .parse()
            .expect("the counter holds a decimal number");
        let next = (value + 1).to_string().into_bytes();
        vault_disk::publish_if_unchanged(&counter, &digest, &next)
            .expect("the locked read-modify-write must not conflict");
    }
}

/// Judgment value, not derived: enough concurrent creators to make the
/// exclusive create genuinely race, few enough to keep the run short.
const CREATE_RACERS: u64 = 8;
/// A few hundred kibibytes. Each child fills it with a byte unique to that
/// child, so a file mixing two children's bytes or cut short cannot equal
/// any child's content.
const CREATE_PAYLOAD_SIZE: usize = 384 * 1024;

#[test]
fn create_exclusive_elects_exactly_one_winner() {
    let test_name = "create_exclusive_elects_exactly_one_winner";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "worker");
        create_child();
        return;
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let target = dir.path().join("target/data.bin");
    // The result, ready, and go files live outside the target's directory.
    let go = dir.path().join("go");
    let ready: Vec<PathBuf> = (0..CREATE_RACERS)
        .map(|worker| dir.path().join(format!("ready-{worker}")))
        .collect();
    let results: Vec<PathBuf> = (0..CREATE_RACERS)
        .map(|worker| dir.path().join(format!("result-{worker}")))
        .collect();
    let mut children = Vec::new();
    for worker in 0..CREATE_RACERS {
        let mut command = support::child_command(test_name, "worker");
        command
            .env(CREATE_TARGET_ENV, &target)
            .env(CREATE_RESULT_ENV, &results[worker as usize])
            .env(CREATE_FILL_ENV, (worker + 1).to_string())
            .env(READY_ENV, &ready[worker as usize])
            .env(GO_ENV, &go);
        children.push(support::TestChild::spawn_from(command).expect("spawn the create worker"));
    }
    let ready_paths: Vec<&Path> = ready.iter().map(PathBuf::as_path).collect();
    support::wait_for_ready_and_open_gate(&ready_paths, &go, &mut children);
    for child in &mut children {
        let status = support::wait_for_exit(child, CHILD_EXIT_DEADLINE);
        let output = child.drained_output();
        support::assert_child_passed(&status, &output);
    }
    let outcomes: Vec<String> = results
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("read the worker's outcome"))
        .collect();
    for (worker, outcome) in outcomes.iter().enumerate() {
        assert!(
            outcome == "created" || outcome == "already-exists",
            "worker {worker} reported an unknown outcome: {outcome:?}"
        );
    }
    let winners: Vec<u64> = (0..CREATE_RACERS)
        .filter(|worker| outcomes[*worker as usize] == "created")
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one concurrent creator may succeed: {outcomes:?}"
    );
    let winner = winners[0];
    let file = std::fs::read(&target).expect("read the created file");
    let expected: Vec<u8> = vec![(winner + 1) as u8; CREATE_PAYLOAD_SIZE];
    assert_eq!(
        file,
        expected,
        "the file must be the winner's content in full ({} bytes found)",
        file.len()
    );
    let entries: Vec<String> = std::fs::read_dir(target.parent().expect("target parent"))
        .expect("read the target directory")
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    assert_eq!(
        entries,
        vec!["data.bin".to_string()],
        "no temp file may remain once every call has returned: {entries:?}"
    );
}

/// Child side of the create race: one `create_exclusive` on the shared
/// target, with a payload unique to this child, and the outcome recorded
/// where the parent can read it. Any other outcome panics the child.
fn create_child() {
    let target =
        PathBuf::from(std::env::var(CREATE_TARGET_ENV).expect("the target path from the parent"));
    let result =
        PathBuf::from(std::env::var(CREATE_RESULT_ENV).expect("the result file from the parent"));
    let fill: u64 = std::env::var(CREATE_FILL_ENV)
        .expect("the fill byte from the parent")
        .parse()
        .expect("the fill byte is a number");
    let ready = PathBuf::from(std::env::var(READY_ENV).expect("the ready file from the parent"));
    let go = PathBuf::from(std::env::var(GO_ENV).expect("the go file from the parent"));
    support::pass_gate(&ready, &go);
    let payload: Vec<u8> = vec![fill as u8; CREATE_PAYLOAD_SIZE];
    match vault_disk::create_exclusive(&target, &payload) {
        Ok(digest) => {
            assert_eq!(
                digest,
                vault_disk::Digest::of(&payload),
                "the returned digest must be the payload's digest"
            );
            std::fs::write(&result, "created").expect("record the outcome");
        }
        Err(vault_disk::CreateErr::AlreadyExists { path }) => {
            assert_eq!(path, target, "AlreadyExists must carry the path as passed");
            std::fs::write(&result, "already-exists").expect("record the outcome");
        }
        Err(other) => panic!("an outcome other than created or already-exists: {other}"),
    }
}

/// Never notified; the holder waits on it to block forever.
static BLOCKER: std::sync::Mutex<()> = std::sync::Mutex::new(());
static BLOCKER_WAIT: std::sync::Condvar = std::sync::Condvar::new();

#[test]
fn killed_lock_holder_releases_the_lock() {
    let test_name = "killed_lock_holder_releases_the_lock";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "holder");
        holder_child();
        return;
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let lock = dir.path().join("held.lock");
    let marker = dir.path().join("marker");
    let mut command = support::child_command(test_name, "holder");
    command
        .env(HOLDER_LOCK_ENV, &lock)
        .env(HOLDER_MARKER_ENV, &marker);
    let mut child = support::TestChild::spawn_from(command).expect("spawn the lock holder");
    support::wait_for_marker(&mut child, &marker);
    assert!(
        PathLock::try_acquire(&lock)
            .expect("try_acquire the held lock")
            .is_none(),
        "the lock must be held by the other process"
    );
    support::kill_and_reap(&mut child);
    // The timeout only bounds a run that would otherwise hang; a released
    // lock is acquirable immediately.
    let reacquired = PathLock::acquire_with_timeout(&lock, Duration::from_secs(5))
        .expect("the lock must be acquirable after the holder dies");
    drop(reacquired);
}

/// Child side: acquire the lock, announce with the marker while holding
/// it, and block forever with the guard alive until the parent kills the
/// process.
fn holder_child() {
    let lock =
        PathBuf::from(std::env::var(HOLDER_LOCK_ENV).expect("the lock path from the parent"));
    let marker =
        PathBuf::from(std::env::var(HOLDER_MARKER_ENV).expect("the marker path from the parent"));
    let _guard = PathLock::acquire(&lock).expect("the holder acquires the lock");
    std::fs::write(&marker, "holding").expect("write the marker while holding the lock");
    // Block forever with the guard alive; the parent ends the process.
    let mut waited = BLOCKER.lock().expect("lock the blocker");
    loop {
        waited = BLOCKER_WAIT.wait(waited).expect("wait on the blocker");
    }
}

/// Two contents of different lengths and different fill bytes, so nothing
/// truncated, empty, or mixed can equal either.
fn publish_contents() -> (Vec<u8>, Vec<u8>) {
    (vec![0x41u8; 256 * 1024], vec![0x42u8; 384 * 1024])
}

/// Judgment value, not derived: enough switches to prove the reads
/// overlapped real publishes, few enough that a healthy run reaches them
/// quickly.
const SWITCHES_TO_OBSERVE: usize = 20;

#[test]
fn reader_never_sees_a_partial_atomic_publish() {
    let test_name = "reader_never_sees_a_partial_atomic_publish";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "publisher");
        publisher_child(false);
        return;
    }
    run_reader_test(test_name);
}

#[test]
fn reader_never_sees_a_partial_cas_publish() {
    let test_name = "reader_never_sees_a_partial_cas_publish";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "publisher");
        publisher_child(true);
        return;
    }
    run_reader_test(test_name);
}

fn run_reader_test(test_name: &str) {
    let dir = tempfile::tempdir().expect("create a temp dir");
    let path = dir.path().join("publish.bin");
    let ready = dir.path().join("ready");
    let stop = dir.path().join("stop");
    let (a, b) = publish_contents();
    std::fs::write(&path, &a).expect("write the starting content");
    let mut command = support::child_command(test_name, "publisher");
    command
        .env(PUBLISH_FILE_ENV, &path)
        .env(PUBLISH_STOP_ENV, &stop)
        .env(PUBLISH_READY_ENV, &ready);
    let mut child = support::TestChild::spawn_from(command).expect("spawn the publisher");
    support::wait_for_marker(&mut child, &ready);
    observe_switches(&mut child, &path, &a, &b);
    std::fs::write(&stop, "stop").expect("create the stop file");
    let status = support::wait_for_exit(&mut child, CHILD_EXIT_DEADLINE);
    let output = child.drained_output();
    support::assert_child_passed(&status, &output);
}

/// Read `path` in a loop until the content has switched sides
/// `SWITCHES_TO_OBSERVE` times. Every read must succeed and equal one of
/// the two contents exactly. Each iteration also fails at once, with the
/// child's complete output, if the child has already exited.
fn observe_switches(child: &mut support::TestChild, path: &Path, a: &[u8], b: &[u8]) {
    // The deadline only bounds a run that would otherwise hang.
    let deadline = Duration::from_secs(30);
    let start = std::time::Instant::now();
    let mut last_is_a: Option<bool> = None;
    let mut switches = 0;
    loop {
        let bytes = std::fs::read(path).expect("a concurrent read must succeed");
        let is_a = bytes == a;
        let is_b = bytes == b;
        assert!(
            is_a || is_b,
            "a reader observed {} bytes that are neither complete content A nor complete content B",
            bytes.len()
        );
        if let Some(was_a) = last_is_a
            && was_a != is_a
        {
            switches += 1;
        }
        last_is_a = Some(is_a);
        if switches >= SWITCHES_TO_OBSERVE {
            return;
        }
        support::fail_if_exited(child, "the publisher");
        if start.elapsed() >= deadline {
            panic!(
                "observed {switches} content switches within {deadline:?}; needed {SWITCHES_TO_OBSERVE}"
            );
        }
    }
}

/// A line the early-exit publisher prints, so a test can tell that the
/// failure message carried the child's output.
const EARLY_EXIT_LINE: &str = "publisher leaving early on purpose (marker 4c1e)";

#[test]
fn reader_fails_at_once_when_the_publisher_exits_early() {
    let test_name = "reader_fails_at_once_when_the_publisher_exits_early";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "publisher");
        early_exit_publisher_child();
        return;
    }
    let result = std::panic::catch_unwind(|| run_reader_test(test_name));
    let payload = match result {
        Err(payload) => payload,
        Ok(()) => panic!("the reader routine returned normally against an early-exiting publisher"),
    };
    let message = if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        panic!("the panic payload is neither a String nor a &str");
    };
    assert!(
        message.contains(EARLY_EXIT_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
    assert!(
        !message.contains("content switches"),
        "the failure came from the switch-count deadline, not the early exit:\n{message}"
    );
}

/// Child side of the early-exit test: announce ready, print the distinctive
/// line, and exit without publishing anything.
fn early_exit_publisher_child() {
    let ready =
        PathBuf::from(std::env::var(PUBLISH_READY_ENV).expect("the ready file from the parent"));
    std::fs::write(&ready, "ready").expect("write the ready file");
    println!("{EARLY_EXIT_LINE}");
}

/// Child side: publish the two contents in a loop, alternating, until the
/// stop file appears. Any error, including a `Conflict`, panics the
/// child. In the compare-and-swap variant the child presents the digest
/// its previous publish returned, starting from a `read_with_digest` of
/// the starting content; it is the only writer, so a `Conflict` is a
/// failure.
fn publisher_child(via_cas: bool) {
    let path =
        PathBuf::from(std::env::var(PUBLISH_FILE_ENV).expect("the publish path from the parent"));
    let stop =
        PathBuf::from(std::env::var(PUBLISH_STOP_ENV).expect("the stop file from the parent"));
    let ready =
        PathBuf::from(std::env::var(PUBLISH_READY_ENV).expect("the ready file from the parent"));
    let (a, b) = publish_contents();
    std::fs::write(&ready, "ready").expect("write the ready file");
    let mut expected: Option<vault_disk::Digest> = if via_cas {
        Some(
            vault_disk::read_with_digest(&path)
                .expect("read the starting content with its digest")
                .1,
        )
    } else {
        None
    };
    let mut publish_b_next = true;
    loop {
        if stop.exists() {
            return;
        }
        let content = if publish_b_next { &b } else { &a };
        if let Some(digest) = expected {
            expected = Some(
                vault_disk::publish_if_unchanged(&path, &digest, content)
                    .expect("publish by compare-and-swap without a conflict"),
            );
        } else {
            vault_disk::atomic::write_bytes_atomically(&path, content).expect("publish atomically");
        }
        publish_b_next = !publish_b_next;
    }
}

/// Three contents that all differ, with different lengths and different
/// fill bytes, so nothing truncated, empty, or mixed can equal any two of
/// them: the starting content, the other process's content, and the content
/// the parent tries to publish.
fn conflict_contents() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        vec![0x31u8; 256 * 1024],
        vec![0x32u8; 384 * 1024],
        vec![0x33u8; 512 * 1024],
    )
}

/// Proves the compare-and-swap refusal with a second real process as the
/// writer: the process replaces the file by a plain write, taking no lock,
/// after the parent read it, and the parent's `publish_if_unchanged` with
/// its earlier digest must come back a `Conflict`.
#[test]
fn publish_after_another_process_writes_conflicts() {
    let test_name = "publish_after_another_process_writes_conflicts";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "writer");
        conflict_writer_child();
        return;
    }
    let (starting, writer, parent) = conflict_contents();
    let dir = tempfile::tempdir().expect("create a temp dir");
    let path = dir.path().join("conflict.bin");
    std::fs::write(&path, &starting).expect("write the starting content");
    let (bytes, digest) =
        vault_disk::read_with_digest(&path).expect("read the starting content with its digest");
    assert_eq!(bytes, starting, "the read must return the starting content");
    let mut command = support::child_command(test_name, "writer");
    command.env(CONFLICT_FILE_ENV, &path);
    let mut child = support::TestChild::spawn_from(command).expect("spawn the writer");
    let status = support::wait_for_exit(&mut child, CHILD_EXIT_DEADLINE);
    let output = child.drained_output();
    support::assert_child_passed(&status, &output);
    let (got_path, got_expected, got_found) =
        match vault_disk::publish_if_unchanged(&path, &digest, &parent) {
            Err(vault_disk::CasErr::Conflict {
                path: got_path,
                expected: got_expected,
                found: got_found,
            }) => (got_path, got_expected, got_found),
            other => panic!("expected CasErr::Conflict, got {other:?}"),
        };
    assert_eq!(got_path, path, "the conflict must carry the path as passed");
    assert_eq!(
        got_expected, digest,
        "the conflict must carry the digest presented"
    );
    assert_eq!(
        got_found,
        Some(vault_disk::Digest::of(&writer)),
        "the conflict must carry the digest of the other process's content"
    );
    let file = std::fs::read(&path).expect("read the file after the conflict");
    assert_eq!(
        file,
        writer,
        "the file must hold the other process's content in full ({} bytes found)",
        file.len()
    );
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .expect("read the file's directory")
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    assert_eq!(
        entries,
        vec!["conflict.bin".to_string()],
        "no temp file may remain once the call has returned: {entries:?}"
    );
}

/// Child side of the cross-process conflict: replace the file with the
/// writer's content by a plain `std::fs::write`, taking no lock and using
/// no library call, so the digest comparison alone must catch the change.
fn conflict_writer_child() {
    let path =
        PathBuf::from(std::env::var(CONFLICT_FILE_ENV).expect("the file path from the parent"));
    let writer = conflict_contents().1;
    std::fs::write(&path, &writer).expect("replace the file with the writer's content");
}

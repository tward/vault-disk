//! Checks on the child-process test support itself.

mod support;

#[test]
#[should_panic(expected = "child did not run exactly one test")]
fn run_isolated_panics_when_no_test_matches() {
    support::run_isolated("no_test_has_this_name", "unused");
}

/// Turn a `catch_unwind` result into the panicked message as a `String`.
/// Accepts a `String` or a `&str` payload; fails on a normal return or on
/// any other payload.
fn panic_message(result: Result<(), Box<dyn std::any::Any + Send>>) -> String {
    let payload = match result {
        Ok(()) => panic!("the call returned normally; it was expected to panic"),
        Err(payload) => payload,
    };
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else {
        panic!("the panic payload is neither a String nor a &str");
    }
}

/// A line the marker child prints, so a test can tell that the failure
/// message carried the child's output.
const MARKER_EXIT_LINE: &str = "marker child leaving early on purpose (tag 9f2d)";

#[test]
fn wait_for_marker_reports_an_early_exit_with_the_child_output() {
    let test_name = "wait_for_marker_reports_an_early_exit_with_the_child_output";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "early-exit");
        println!("{MARKER_EXIT_LINE}");
        return;
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let marker = dir.path().join("marker");
    let mut child = support::TestChild::spawn_from(support::child_command(test_name, "early-exit"))
        .expect("spawn the early-exiting child");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::wait_for_marker(&mut child, &marker);
    }));
    let message = panic_message(result);
    assert!(
        message.contains("exited before the marker appeared"),
        "the failure must name the early exit:\n{message}"
    );
    assert!(
        message.contains(MARKER_EXIT_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
}

/// A line the gate child prints, so a test can tell that the failure
/// message carried the child's output.
const GATE_EXIT_LINE: &str = "gate child leaving early on purpose (tag 7a3b)";

#[test]
fn wait_for_ready_and_open_gate_reports_an_early_exit_with_the_child_output() {
    let test_name = "wait_for_ready_and_open_gate_reports_an_early_exit_with_the_child_output";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "early-exit");
        println!("{GATE_EXIT_LINE}");
        return;
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let ready = dir.path().join("ready");
    let go = dir.path().join("go");
    let mut children = vec![
        support::TestChild::spawn_from(support::child_command(test_name, "early-exit"))
            .expect("spawn the early-exiting child"),
    ];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::wait_for_ready_and_open_gate(&[&ready], &go, &mut children);
    }));
    let message = panic_message(result);
    assert!(
        message.contains("exited before the gate opened"),
        "the failure must name the early exit:\n{message}"
    );
    assert!(
        message.contains(GATE_EXIT_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
    assert!(
        !go.exists(),
        "the gate must not open for an early-exiting child"
    );
}

/// A line the early-exiting child prints, so a test can tell that the
/// `kill_and_reap` failure message carried the child's output.
#[cfg(unix)]
const KILL_REAP_EXIT_LINE: &str = "kill-and-reap child leaving early on purpose (tag 4c8e)";

#[test]
#[cfg(unix)]
fn kill_and_reap_reports_a_non_signal_exit_with_the_child_output() {
    let test_name = "kill_and_reap_reports_a_non_signal_exit_with_the_child_output";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "early-exit");
        println!("{KILL_REAP_EXIT_LINE}");
        return;
    }
    let mut child = support::TestChild::spawn_from(support::child_command(test_name, "early-exit"))
        .expect("spawn the early-exiting child");
    support::wait_for_exit(&mut child, std::time::Duration::from_secs(60));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::kill_and_reap(&mut child);
    }));
    let message = panic_message(result);
    assert!(
        message.contains("did not die from a signal"),
        "the failure must name the non-signal exit:\n{message}"
    );
    assert!(
        message.contains(KILL_REAP_EXIT_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
}

/// A line the lingering child prints, so a test can tell that the
/// `wait_for_exit` deadline message carried the child's output.
const LINGER_LINE: &str = "lingering child on purpose (tag b41f)";

/// Environment variable that names the marker path the lingering child
/// creates once its line has been printed and flushed.
const LINGER_MARKER_ENV: &str = "VAULT_DISK_TEST_CHILD_SUPPORT_MARKER";

#[test]
fn wait_for_exit_reports_a_deadline_with_the_child_output() {
    let test_name = "wait_for_exit_reports_a_deadline_with_the_child_output";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "linger");
        let marker =
            std::env::var(LINGER_MARKER_ENV).expect("the marker path environment variable");
        println!("{LINGER_LINE}");
        use std::io::Write;
        std::io::stdout()
            .flush()
            .expect("flush stdout before the marker appears");
        std::fs::write(&marker, "marker").expect("write the marker file");
        loop {
            std::thread::park();
        }
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let marker = dir.path().join("marker");
    let mut command = support::child_command(test_name, "linger");
    command.env(LINGER_MARKER_ENV, &marker);
    let mut child = support::TestChild::spawn_from(command).expect("spawn the lingering child");
    support::wait_for_marker(&mut child, &marker);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::wait_for_exit(&mut child, std::time::Duration::from_millis(100));
    }));
    let message = panic_message(result);
    assert!(
        message.contains("did not exit within"),
        "the failure must name the deadline:\n{message}"
    );
    assert!(
        message.contains(LINGER_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
}

/// The child side of the deadline tests: print the distinctive line,
/// flush stdout, write the signal file whose path arrives in
/// `LINGER_MARKER_ENV`, then park forever so the child is still running
/// when the deadline passes.
fn linger_child(line: &str) -> ! {
    let printed = std::env::var(LINGER_MARKER_ENV).expect("the marker path environment variable");
    println!("{line}");
    use std::io::Write;
    std::io::stdout()
        .flush()
        .expect("flush stdout before the marker appears");
    std::fs::write(&printed, "marker").expect("write the marker file");
    loop {
        std::thread::park();
    }
}

/// A line the lingering child prints, so a test can tell that the
/// `wait_for_marker` deadline message carried the child's output.
const LINGER_MARKER_LINE: &str = "lingering marker child on purpose (tag 5e0c)";

#[test]
fn wait_for_marker_reports_a_deadline_with_the_child_output() {
    let test_name = "wait_for_marker_reports_a_deadline_with_the_child_output";
    if let Some(role) = support::child_role() {
        assert_eq!(role, "linger");
        linger_child(LINGER_MARKER_LINE);
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let printed = dir.path().join("printed");
    let marker = dir.path().join("marker");
    let mut command = support::child_command(test_name, "linger");
    command.env(LINGER_MARKER_ENV, &printed);
    let mut child = support::TestChild::spawn_from(command).expect("spawn the lingering child");
    support::wait_for_marker(&mut child, &printed);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::wait_for_marker_within(&mut child, &marker, std::time::Duration::from_millis(100));
    }));
    let message = panic_message(result);
    assert!(
        message.contains("marker did not appear within"),
        "the failure must name the deadline:\n{message}"
    );
    assert!(
        message.contains(LINGER_MARKER_LINE),
        "the failure message must carry the child's distinctive line:\n{message}"
    );
}

/// A line the first lingering gate child prints, so a test can tell that
/// the gate deadline message carried the child's output.
const LINGER_GATE_A_LINE: &str = "lingering gate child a on purpose (tag 8d2a)";

/// A line the second lingering gate child prints, so a test can tell that
/// the gate deadline message carried the child's output.
const LINGER_GATE_B_LINE: &str = "lingering gate child b on purpose (tag 1c7f)";

#[test]
fn wait_for_ready_and_open_gate_reports_a_deadline_with_every_child_output() {
    let test_name = "wait_for_ready_and_open_gate_reports_a_deadline_with_every_child_output";
    if let Some(role) = support::child_role() {
        let line = match role.as_str() {
            "linger-a" => LINGER_GATE_A_LINE,
            "linger-b" => LINGER_GATE_B_LINE,
            other => panic!("unexpected child role: {other}"),
        };
        linger_child(line);
    }
    let dir = tempfile::tempdir().expect("create a temp dir");
    let printed_a = dir.path().join("printed-a");
    let printed_b = dir.path().join("printed-b");
    let ready_a = dir.path().join("ready-a");
    let ready_b = dir.path().join("ready-b");
    let go = dir.path().join("go");
    let mut command_a = support::child_command(test_name, "linger-a");
    command_a.env(LINGER_MARKER_ENV, &printed_a);
    let mut command_b = support::child_command(test_name, "linger-b");
    command_b.env(LINGER_MARKER_ENV, &printed_b);
    let mut children = vec![
        support::TestChild::spawn_from(command_a).expect("spawn the first lingering child"),
        support::TestChild::spawn_from(command_b).expect("spawn the second lingering child"),
    ];
    support::wait_for_marker(&mut children[0], &printed_a);
    support::wait_for_marker(&mut children[1], &printed_b);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::wait_for_ready_and_open_gate_within(
            &[&ready_a, &ready_b],
            &go,
            &mut children,
            std::time::Duration::from_millis(100),
        );
    }));
    let message = panic_message(result);
    assert!(
        message.contains("not every ready file appeared within"),
        "the failure must name the deadline:\n{message}"
    );
    assert!(
        message.contains(LINGER_GATE_A_LINE),
        "the failure message must carry the first child's distinctive line:\n{message}"
    );
    assert!(
        message.contains(LINGER_GATE_B_LINE),
        "the failure message must carry the second child's distinctive line:\n{message}"
    );
    assert!(
        !go.exists(),
        "the gate must not open for lingering children"
    );
}

#[test]
fn dir_entry_names_panics_naming_a_missing_directory() {
    let dir = tempfile::tempdir().expect("create a temp dir");
    let missing = dir.path().join("never-created");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        support::dir_entry_names(&missing);
    }));
    let message = panic_message(result);
    let missing_display = missing.display().to_string();
    assert!(
        message.contains(&missing_display),
        "the failure must name the missing directory as Path::display renders it:\n{message}"
    );
}

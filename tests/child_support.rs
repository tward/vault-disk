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

//! Test support for running a test in a child process.
//!
//! A test that needs a process where nothing else runs (for example to
//! assert on a process-wide counter) re-executes the current test binary
//! filtered to itself, with a role environment variable telling the child
//! what to run. The library reads no environment variable; only test code
//! does.

#![allow(dead_code)]

/// Environment variable that marks this process as a re-executed child.
pub const CHILD_ROLE_ENV: &str = "VAULT_DISK_TEST_CHILD_ROLE";

/// The child role when this process is a re-executed child, `None` in the
/// parent process.
pub fn child_role() -> Option<String> {
    std::env::var(CHILD_ROLE_ENV).ok()
}

/// A command that re-executes the current test binary with only
/// `test_name` running and `CHILD_ROLE_ENV` set to `role`. The caller may
/// add more environment variables (for paths and parameters) before
/// spawning.
pub fn child_command(test_name: &str, role: &str) -> std::process::Command {
    let mut command =
        std::process::Command::new(std::env::current_exe().expect("test executable path"));
    command
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(CHILD_ROLE_ENV, role);
    command
}

/// Run `test_name` in a child process with `CHILD_ROLE_ENV` set to `role`
/// and wait for it to finish. Panics with the child's output unless the
/// child exited successfully **and** its output shows exactly one test
/// passed. A filter that matches nothing exits successfully having run
/// zero tests, and that is treated as a failure.
pub fn run_isolated(test_name: &str, role: &str) {
    let output = child_command(test_name, role)
        .output()
        .expect("failed to spawn child test process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child exited with {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "child did not run exactly one test\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

//! Test support for running a test in a child process.
//!
//! A test that needs a process where nothing else runs (for example to
//! assert on a process-wide counter) re-executes the current test binary
//! filtered to itself, with a role environment variable telling the child
//! what to run. The library reads no environment variable; only test code
//! does.
//!
//! The module also holds the strict directory listing that the leftover
//! scans and the source-file walk in `tests/invariants.rs` use.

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

/// The pass condition every child test process in this suite is held to:
/// the child exited successfully **and** its output shows exactly one test
/// passed. A filter that matches nothing exits successfully having run
/// zero tests, and that is treated as a failure.
pub fn assert_child_passed(status: &std::process::ExitStatus, output: &str) {
    assert!(
        status.success(),
        "child exited with {status}\noutput:\n{output}"
    );
    assert!(
        output.contains("test result: ok. 1 passed"),
        "child did not run exactly one test\noutput:\n{output}"
    );
}

/// Run `test_name` in a child process with `CHILD_ROLE_ENV` set to `role`
/// and wait for it to finish. Panics with the child's output unless the
/// child satisfies [`assert_child_passed`].
pub fn run_isolated(test_name: &str, role: &str) {
    let output = child_command(test_name, role)
        .output()
        .expect("failed to spawn child test process");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_child_passed(&output.status, &format!("{stdout}\n{stderr}"));
}

/// A child test process whose stdout and stderr are piped and drained by
/// background threads, so a blocked child cannot stall on a full output
/// pipe.
pub struct TestChild {
    child: std::process::Child,
    output: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    drain: Vec<std::thread::JoinHandle<()>>,
}

impl TestChild {
    /// Spawn `command` with piped stdout and stderr, draining both into
    /// memory in background threads.
    pub fn spawn_from(mut command: std::process::Command) -> std::io::Result<Self> {
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let out = output.clone();
        let stdout_thread = std::thread::spawn(move || drain_into(stdout, &out));
        let out = output.clone();
        let stderr_thread = std::thread::spawn(move || drain_into(stderr, &out));
        Ok(TestChild {
            child,
            output,
            drain: vec![stdout_thread, stderr_thread],
        })
    }

    /// The child's complete output. Joins the drain threads first, so call
    /// it only after the child has exited; while the child still runs its
    /// pipes stay open and the join would block.
    pub fn drained_output(&mut self) -> String {
        for handle in self.drain.drain(..) {
            handle.join().expect("output drain thread panicked");
        }
        let guard = self.output.lock().expect("output mutex poisoned");
        String::from_utf8_lossy(&guard).into_owned()
    }
}

impl Drop for TestChild {
    /// A child still running when this is dropped is killed and reaped, so
    /// a failing test never leaves a child process behind.
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Fail if the child has already exited. `who` names the child in the
/// failure message, which carries the child's complete output.
/// A failed poll of the child panics with a message that carries the
/// poll error, and reads no output.
pub fn fail_if_exited(child: &mut TestChild, who: &str) {
    match child.child.try_wait() {
        Ok(Some(status)) => {
            let output = child.drained_output();
            panic!("{who} exited early with {status}\noutput:\n{output}");
        }
        Ok(None) => {}
        Err(source) => panic!("failed to poll the child: {source}"),
    }
}

fn drain_into(
    pipe: impl std::io::Read + Send + 'static,
    output: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    use std::io::Read;
    let mut reader = std::io::BufReader::new(pipe);
    let mut buffer = [0u8; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => output
                .lock()
                .expect("output mutex poisoned")
                .extend_from_slice(&buffer[..n]),
            Err(_) => break,
        }
    }
}

/// Wait until `marker` exists. The marker is checked once more if the
/// child is seen to have exited, and the function returns normally
/// if it exists by then; otherwise it fails with the child's complete
/// output, taken after the output drains finish. When the deadline
/// passes, the child is killed and the helper fails with a message that
/// carries the child's complete output, taken after the reap and after
/// the output drains finish. On the deadline path, the only case that
/// reads no output is a failed reap, where the child could not be
/// reaped. A failed poll of the child panics with a message that
/// carries the poll error, and reads no output. The bound is 30
/// seconds, and the deadline is a heuristic that only bounds a run that
/// would otherwise hang.
pub fn wait_for_marker(child: &mut TestChild, marker: &std::path::Path) {
    wait_for_marker_within(child, marker, std::time::Duration::from_secs(30));
}

/// The deadline-taking form of [`wait_for_marker`], where the caller
/// supplies `deadline` instead of the fixed 30-second bound. The marker
/// is checked once more if the child is seen to have exited, and the
/// function returns normally if it exists by then; otherwise it fails
/// with the child's complete output, taken after the output drains
/// finish. When the deadline passes, the child is killed and the helper
/// fails with a message that carries the child's complete output, taken
/// after the reap and after the output drains finish. On the deadline
/// path, the only case that reads no output is a failed reap, where the
/// child could not be reaped. A failed poll of the child panics with a
/// message that carries the poll error, and reads no output. The
/// deadline is a heuristic that only bounds a run that would otherwise
/// hang.
pub fn wait_for_marker_within(
    child: &mut TestChild,
    marker: &std::path::Path,
    deadline: std::time::Duration,
) {
    let start = std::time::Instant::now();
    loop {
        if marker.exists() {
            return;
        }
        match child.child.try_wait() {
            Ok(Some(status)) => {
                if marker.exists() {
                    return;
                }
                let output = child.drained_output();
                panic!("child exited before the marker appeared with {status}\noutput:\n{output}");
            }
            Ok(None) => {}
            Err(source) => panic!("failed to poll the child: {source}"),
        }
        if start.elapsed() >= deadline {
            let _ = child.child.kill();
            match child.child.wait() {
                Ok(_) => {
                    let output = child.drained_output();
                    panic!("marker did not appear within {deadline:?}\noutput:\n{output}");
                }
                Err(source) => panic!(
                    "marker did not appear within {deadline:?}; failed to reap the child: {source}"
                ),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Kill the child, reap it, and assert that it was terminated by signal 9.
/// On every failure path the panic message carries the child's complete
/// output, taken after the child is reaped and the output drains finish.
/// The only path that reads no output is a failed reap, where the child
/// could not be reaped.
#[cfg(unix)]
pub fn kill_and_reap(child: &mut TestChild) {
    use std::os::unix::process::ExitStatusExt;
    let kill = child.child.kill();
    let status = match child.child.wait() {
        Ok(status) => status,
        Err(source) => match &kill {
            Err(kill_error) => {
                panic!("failed to reap the child: {source}; failed to kill the child: {kill_error}")
            }
            Ok(()) => panic!("failed to reap the child: {source}"),
        },
    };
    if let Err(source) = &kill {
        let output = child.drained_output();
        panic!("failed to kill the child: {source}\noutput:\n{output}");
    }
    let signal = match status.signal() {
        Some(signal) => signal,
        None => {
            let output = child.drained_output();
            panic!("the child did not die from a signal: {status}\noutput:\n{output}");
        }
    };
    if signal != 9 {
        let output = child.drained_output();
        panic!("the child was terminated by signal {signal}\noutput:\n{output}");
    }
}

/// Poll until the child has exited and return its exit status. If the
/// deadline passes, kills the child and fails; the failure message
/// carries the child's complete output, taken after the child is reaped
/// and the output drains finish. On the deadline path, the only case
/// that reads no output is a failed reap, where the child could not be
/// reaped. A failed poll of the child panics with a message that
/// carries the poll error, and reads no output. The deadline is a
/// heuristic that only bounds a run that would otherwise hang.
pub fn wait_for_exit(
    child: &mut TestChild,
    deadline: std::time::Duration,
) -> std::process::ExitStatus {
    let start = std::time::Instant::now();
    loop {
        match child.child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) => {}
            Err(source) => panic!("failed to poll the child: {source}"),
        }
        if start.elapsed() >= deadline {
            let _ = child.child.kill();
            match child.child.wait() {
                Ok(_) => {
                    let output = child.drained_output();
                    panic!("child did not exit within {deadline:?}\noutput:\n{output}");
                }
                Err(source) => panic!(
                    "child did not exit within {deadline:?}; failed to reap the child: {source}"
                ),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Write a child's ready file, announcing that it is set up and waiting for
/// the start gate.
pub fn announce_ready(path: &std::path::Path) {
    std::fs::write(path, "ready").expect("write the ready file");
}

/// Poll until the go file `go` exists. Panics if the deadline passes; the
/// deadline is a heuristic that only bounds a run that would otherwise
/// hang.
pub fn wait_for_go(go: &std::path::Path) {
    let deadline = std::time::Duration::from_secs(30);
    let start = std::time::Instant::now();
    while !go.exists() {
        if start.elapsed() >= deadline {
            panic!(
                "the go file {} did not appear within {deadline:?}",
                go.display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Announce this child is ready and block until the parent opens the gate.
pub fn pass_gate(ready: &std::path::Path, go: &std::path::Path) {
    announce_ready(ready);
    wait_for_go(go);
}

/// Wait until every ready file in `ready` exists, then create the go
/// file so the children's calls overlap instead of running one after
/// another. The ready files are checked once more if a child is seen to
/// have exited, and the gate is opened if every ready file exists by
/// then; otherwise it fails with that child's complete output, taken
/// after the output drains finish. When the deadline passes, every
/// child is killed and the helper fails with a message that carries the
/// complete output of every child it killed, taken after the reap and
/// after the output drains finish. On the deadline path, the only case
/// that reads no output is a failed reap: if any child cannot be
/// reaped, the message names each failed reap and no child's output is
/// read. A failed poll of a child panics with a message that carries
/// that child's index and the poll error, and no child's output is
/// read. The bound is 30 seconds, and the deadline is a heuristic that
/// only bounds a run that would otherwise hang.
pub fn wait_for_ready_and_open_gate(
    ready: &[&std::path::Path],
    go: &std::path::Path,
    children: &mut [TestChild],
) {
    wait_for_ready_and_open_gate_within(ready, go, children, std::time::Duration::from_secs(30));
}

/// The deadline-taking form of [`wait_for_ready_and_open_gate`], where
/// the caller supplies `deadline` instead of the fixed 30-second bound.
/// Wait until every ready file in `ready` exists, then create the go
/// file so the children's calls overlap instead of running one after
/// another. The ready files are checked once more if a child is seen to
/// have exited, and the gate is opened if every ready file exists by
/// then; otherwise it fails with that child's complete output, taken
/// after the output drains finish. When the deadline passes, every
/// child is killed and the helper fails with a message that carries the
/// complete output of every child it killed, taken after the reap and
/// after the output drains finish. On the deadline path, the only case
/// that reads no output is a failed reap: if any child cannot be
/// reaped, the message names each failed reap and no child's output is
/// read. A failed poll of a child panics with a message that carries
/// that child's index and the poll error, and no child's output is
/// read. The deadline is a heuristic that only bounds a run that would
/// otherwise hang.
pub fn wait_for_ready_and_open_gate_within(
    ready: &[&std::path::Path],
    go: &std::path::Path,
    children: &mut [TestChild],
    deadline: std::time::Duration,
) {
    let start = std::time::Instant::now();
    loop {
        if ready.iter().all(|path| path.exists()) {
            std::fs::write(go, "go").expect("open the start gate");
            return;
        }
        for (index, child) in children.iter_mut().enumerate() {
            match child.child.try_wait() {
                Ok(Some(status)) => {
                    if ready.iter().all(|path| path.exists()) {
                        std::fs::write(go, "go").expect("open the start gate");
                        return;
                    }
                    let output = child.drained_output();
                    panic!(
                        "child {index} exited before the gate opened with {status}\noutput:\n{output}"
                    );
                }
                Ok(None) => {}
                Err(source) => panic!("failed to poll child {index}: {source}"),
            }
        }
        if start.elapsed() >= deadline {
            let mut failed_reaps = Vec::new();
            for (index, child) in children.iter_mut().enumerate() {
                let _ = child.child.kill();
                if let Err(source) = child.child.wait() {
                    failed_reaps.push((index, source));
                }
            }
            let mut message = format!("not every ready file appeared within {deadline:?}");
            if failed_reaps.is_empty() {
                for (index, child) in children.iter_mut().enumerate() {
                    let output = child.drained_output();
                    message.push_str(&format!("\nchild {index} output:\n{output}"));
                }
            } else {
                for (index, source) in &failed_reaps {
                    message.push_str(&format!("; failed to reap child {index}: {source}"));
                }
            }
            panic!("{message}");
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The name of every entry in `dir`, in the order `std::fs::read_dir`
/// yields them. Panics when the directory cannot be opened for reading,
/// when an entry cannot be read, or when an entry's name is not UTF-8; it
/// drops no entry.
pub fn dir_entry_names(dir: &std::path::Path) -> Vec<String> {
    let read_dir = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("cannot open directory {} for reading: {err}", dir.display()));
    let mut names = Vec::new();
    for entry in read_dir {
        let entry = entry.unwrap_or_else(|err| {
            panic!("cannot read an entry of directory {}: {err}", dir.display())
        });
        let name = entry.file_name();
        names.push(name.into_string().unwrap_or_else(|name| {
            panic!(
                "entry name in directory {} is not UTF-8: {name:?}",
                dir.display()
            )
        }));
    }
    names
}

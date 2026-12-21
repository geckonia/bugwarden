//! Re-run one test of the including binary in a child process whose
//! environment the parent sets on the `Command` before spawning.
//!
//! Included by `#[path]` from each user rather than declared in
//! `common/mod.rs`: that module is compiled into every test binary that
//! says `mod common;`, so a helper only some of them use would be
//! `dead_code` in the rest, which `-D warnings` rejects (#167).
//! `tests/panic_hook.rs` re-executes itself the same way for fd 2; this
//! is the environment-case form, shared by `tests/env_config.rs` and
//! `tests/otel_env.rs` so the deadline and the exactly-one-test guard
//! cannot drift between them.
//!
//! A child process is the only sound isolation for a real-environment
//! case: edition 2024 makes `env::set_var`/`remove_var` unsafe and the
//! workspace forbids `unsafe`, and one test in a binary does not make
//! the process single-threaded — libtest's harness stays alive while
//! the test runs on a worker, so an in-process mutation has no SAFETY
//! case. Variables set or removed on the `Command` are in place before
//! exec, so no thread in the child ever races them, and the child
//! reads the real environment exactly as the deployed binary does.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A child that has not exited by now is a defect in the child, not a
/// slow machine: it parses a command line or resolves a configuration
/// and returns.
const CHILD_BUDGET: Duration = Duration::from_secs(20);

/// As much of a stream as a failure message should carry: a child that
/// went wrong can be holding a great deal of it.
fn excerpt(stream: &str) -> &str {
    match stream.char_indices().nth(2_000) {
        Some((end, _)) => &stream[..end],
        None => stream,
    }
}

/// Spawn this binary running exactly `test`, with `case_var=case` naming
/// the case the child half dispatches on, every variable in `scrub`
/// removed and every pair in `set` set — all on the `Command`, before
/// spawning. Returns the child's stdout; a child that fails, hangs, or
/// runs anything but exactly the one test fails the parent with the
/// child's own output, so a rename that missed the test name cannot
/// pass on zero tests.
pub fn run_child(
    test: &str,
    case_var: &str,
    case: &str,
    scrub: &[&str],
    set: &[(&str, &str)],
) -> String {
    let exe = std::env::current_exe().expect("a test binary knows its own path");
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", test, "--nocapture"])
        .env(case_var, case)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in scrub {
        cmd.env_remove(var);
    }
    for (var, value) in set {
        cmd.env(var, value);
    }
    let mut child = cmd.spawn().expect("the child test binary must start");
    // Drain both pipes on threads while polling: a child filling a pipe
    // buffer must not deadlock against a parent waiting for it to exit.
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout_pipe.read_to_string(&mut buf);
        buf
    });
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stderr_pipe.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + CHILD_BUDGET;
    let status = loop {
        match child.try_wait().expect("the child must be waitable") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let stdout = stdout_reader.join().unwrap_or_default();
                let stderr = stderr_reader.join().unwrap_or_default();
                panic!(
                    "child case {case} must exit within {CHILD_BUDGET:?}\n{}\n{}",
                    excerpt(&stdout),
                    excerpt(&stderr)
                );
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let stdout = stdout_reader.join().expect("the stdout reader must finish");
    let stderr = stderr_reader.join().expect("the stderr reader must finish");
    assert!(
        status.success() && stdout.contains("1 passed"),
        "child case {case} must run exactly {test} and pass: {status:?}\n{}\n{}",
        excerpt(&stdout),
        excerpt(&stderr)
    );
    stdout
}

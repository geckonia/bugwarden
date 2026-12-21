//! Process-environment test for the OTLP exporter configuration.
//!
//! The case runs in a child process: the parent re-executes this
//! binary's one test with the variables set or removed on the
//! `Command` before spawning (`common/child_case.rs`). Mutating this
//! process's environment is not an option — edition 2024 makes
//! `set_var`/`remove_var` unsafe, the workspace forbids `unsafe`,
//! and one test in a binary does not make the process
//! single-threaded, so there is no SAFETY case for doing it
//! in-process. The child reads the environment it was exec'd with,
//! exactly as the deployed binary does; `env_config.rs` carries the
//! other real-environment cases the same way.

use bugwarden::otel::{ENDPOINT_VAR, ENV_VARS, OtelEnv, PROTOCOL_VAR, resolve};

#[path = "common/child_case.rs"]
mod child_case;

/// Set by the parent on the child it spawns; its presence is the
/// whole of what tells the two roles apart. Named for this file so
/// an ambient value is implausible rather than merely unlikely.
const CHILD_VAR: &str = "BUGWARDEN_OTEL_ENV_CHILD";

/// The test the parent asks the child to run, spelled out because
/// `--exact` needs it as a string. A rename that missed this line
/// makes the child run zero tests, which `run_child` refuses.
const CHILD_TEST: &str = "emptied_protocol_reads_as_unset";

/// The child half: the cleared-variable idiom reaches `from_env`,
/// not just `resolve` — an emptied protocol must read as absence
/// there, or a fleet-wide empty default refuses to start an
/// exporting server.
fn child() {
    let env = OtelEnv::from_env();
    assert!(
        env.protocol.is_none(),
        "an emptied protocol must read as unset"
    );
    assert!(
        resolve(&env)
            .expect("an emptied protocol resolves")
            .is_some(),
        "an emptied protocol must leave export on"
    );
}

#[test]
fn emptied_protocol_reads_as_unset() {
    if std::env::var_os(CHILD_VAR).is_some() {
        return child();
    }
    // Every OTEL variable removed on the child, then the endpoint
    // set and the protocol emptied: absence and set-but-empty are
    // different rows, and only the parent can stage both without
    // mutating a live process.
    child_case::run_child(
        CHILD_TEST,
        CHILD_VAR,
        "emptied-protocol",
        &ENV_VARS,
        &[(ENDPOINT_VAR, "http://c:4318"), (PROTOCOL_VAR, "")],
    );
}

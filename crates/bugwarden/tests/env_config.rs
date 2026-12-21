//! Configuration read from the REAL process environment.
//!
//! Every case runs in a child process: the parent re-executes this
//! binary's one test with the case named in [`CHILD_VAR`] and the
//! variables set or removed on the `Command` before spawning
//! (`common/child_case.rs`). Mutating this process's environment is
//! not an option — edition 2024 makes `set_var`/`remove_var` unsafe,
//! the workspace forbids `unsafe`, and one test in a binary does not
//! make the process single-threaded, so there is no SAFETY case for
//! doing it in-process. The child reads the environment it was
//! exec'd with, exactly as the deployed binary does. Put new
//! environment cases in the parent's table and the child's dispatch
//! rather than beside the test.
//!
//! Coverage contract (each of these mutations must fail this test):
//! - dropping `env = "MCP_ALLOWED_HOSTS"` or `env = "BUGZILLA_USE_AUTH_HEADER"`;
//! - keeping the empty entry `MCP_ALLOWED_HOSTS=` produces, which would turn
//!   Host validation ON with nothing matchable and refuse every request;
//! - not splitting `MCP_ALLOWED_HOSTS=a b.example` on whitespace (a space is part of the authority);
//! - letting the environment override the command line;
//! - reading an OTLP variable from anywhere but the process environment, or
//!   letting an emptied `OTEL_EXPORTER_OTLP_ENDPOINT` leave export on;
//! - dropping `env = "BUGWARDEN_AUDIT_CONFIG"`, widening the exact-bytes
//!   `none` sentinel, or letting mere absence of the variable select
//!   OTLP-only auditing (the file may only be disabled explicitly).

use std::path::Path;

use bugwarden::audit::{SinkSelection, select_sinks};
use bugwarden::config::Cli;
use bugwarden::otel::{self, OtelEnv};
use clap::Parser as _;

#[path = "common/child_case.rs"]
mod child_case;
#[path = "common/scrub_env.rs"]
mod scrub_env;

/// Set by the parent on each child it spawns, naming the case the
/// child half runs; its presence is what tells the two roles apart.
/// Named for this file so an ambient value is implausible rather than
/// merely unlikely.
const CHILD_VAR: &str = "BUGWARDEN_ENV_CONFIG_CHILD";

/// The test the parent asks the child to run, spelled out because
/// `--exact` needs it as a string. A rename that missed this line
/// makes the child run zero tests, which `run_child` refuses.
const CHILD_TEST: &str = "every_flag_is_settable_from_the_environment";

/// The spellings compared value for value between the two bool flags:
/// the literal `true`/`false` clap takes, and the ones it refuses.
const BOOL_VALUES: [&str; 11] = [
    "true", "false", "TRUE", "True", "1", "0", "yes", "no", "on", "off", "",
];

/// Parse a minimal command line, so only the variable under test decides.
fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    let mut argv = vec![
        "bugwarden",
        "--bugzilla-server",
        "https://bugzilla.example.com",
    ];
    argv.extend_from_slice(args);
    Cli::try_parse_from(argv)
}

/// The child half: assert what the environment this process was
/// exec'd with makes the configuration read. An unknown case panics,
/// so a parent-table typo fails rather than passing vacuously. The
/// `bool:` cases print their outcome instead of asserting: parity
/// between the two flags is a relation between two children, so the
/// parent owns that assertion.
fn child(case: &str) {
    match case {
        // One variable carries the whole allowed-hosts list,
        // comma-separated, with whitespace around commas trimmed.
        "hosts-list" => {
            let cli = parse(&[]).expect("a host list parses");
            assert_eq!(
                cli.resolved_allowed_hosts(),
                ["a.example:8000", "b.example"],
                "MCP_ALLOWED_HOSTS must reach --allowed-hosts as separate entries"
            );
        }
        // A missing-comma typo stays one entry and is refused.
        // Splitting on whitespace would manufacture `a` and
        // `b.example`.
        "hosts-space-typo" => {
            let cli = parse(&[]).expect("a space-containing value parses");
            assert_eq!(
                cli.resolved_allowed_hosts(),
                ["a b.example"],
                "MCP_ALLOWED_HOSTS must not split a single entry on whitespace"
            );
            assert!(
                cli.checked_allowed_hosts().is_err(),
                "a space-containing typo is a startup error, not two authorities"
            );
        }
        // `MCP_ALLOWED_HOSTS=` is the set-but-empty "unset" idiom of
        // unit files and container specs (as for
        // BUGZILLA_API_KEY_FILE): it names no host, so Host
        // validation stays off. Keeping the empty entry would instead
        // switch validation on with nothing rmcp can match, refusing
        // every Host.
        "hosts-empty" => {
            let cli = parse(&[]).expect("an empty value parses");
            assert!(
                cli.resolved_allowed_hosts().is_empty(),
                "MCP_ALLOWED_HOSTS= must read as unset, leaving Host validation off"
            );
            assert!(
                cli.checked_allowed_hosts()
                    .expect("empty is unset, not an error")
                    .is_none(),
                "MCP_ALLOWED_HOSTS= must leave Host validation off"
            );
        }
        // Precedence: the command line wins over the environment (I9
        // is not at stake either way — naming hosts only ever narrows
        // what is served).
        "hosts-cli-wins" => {
            let cli = parse(&["--allowed-hosts", "cli.example"]).expect("the flag parses");
            assert_eq!(
                cli.resolved_allowed_hosts(),
                ["cli.example"],
                "--allowed-hosts must win over MCP_ALLOWED_HOSTS"
            );
        }
        // The OTLP export knobs are read by `bugwarden::otel`, never
        // by clap, so nothing in the flag cases would notice if
        // `OtelEnv::from_env` stopped reading one.
        "otel-off" => {
            assert!(
                otel::resolve(&OtelEnv::from_env())
                    .expect("an environment with no endpoint resolves")
                    .is_none(),
                "with no OTEL_EXPORTER_OTLP_ENDPOINT the export must be off"
            );
        }
        "otel-endpoint" => {
            let cfg = otel::resolve(&OtelEnv::from_env())
                .expect("an endpoint resolves")
                .expect("an endpoint means export is on");
            assert_eq!(
                cfg.service_name(),
                "bugwarden-edge",
                "OTEL_SERVICE_NAME must reach the exported resource"
            );
        }
        // The set-but-empty "unset" idiom again, and here it is the
        // off switch for the whole feature.
        "otel-endpoint-empty" => {
            assert!(
                otel::resolve(&OtelEnv::from_env())
                    .expect("an emptied endpoint resolves")
                    .is_none(),
                "OTEL_EXPORTER_OTLP_ENDPOINT= must read as unset, leaving export off"
            );
        }
        // A protocol this build cannot speak is a startup error —
        // but only once an endpoint makes the transport matter.
        "otel-protocol-grpc-no-endpoint" => {
            assert!(
                otel::resolve(&OtelEnv::from_env())
                    .expect("no endpoint decides everything")
                    .is_none(),
                "with export off the protocol is not consulted"
            );
        }
        "otel-protocol-grpc" => {
            let err = otel::resolve(&OtelEnv::from_env())
                .err()
                .expect("grpc must be refused");
            assert!(
                format!("{err}").contains("OTEL_EXPORTER_OTLP_PROTOCOL"),
                "the refusal must name the variable: {err}"
            );
        }
        // Sink selection (issue #31, revised 2026-08-18). The
        // variable reaches the selection, and the literal `none` —
        // exact bytes — is the ONLY spelling that disables the audit
        // file; absence beside an OTLP endpoint refuses startup
        // rather than silently going fileless.
        "audit-path" => {
            let cli = parse(&[]).expect("a config path parses");
            assert_eq!(
                select_sinks(cli.audit_config.as_deref(), false).expect("file only"),
                SinkSelection::FileOnly,
                "BUGWARDEN_AUDIT_CONFIG must reach the sink selection"
            );
            assert_eq!(
                select_sinks(cli.audit_config.as_deref(), true).expect("both sinks"),
                SinkSelection::Both
            );
        }
        "audit-none" => {
            let cli = parse(&[]).expect("the sentinel parses");
            assert_eq!(
                select_sinks(cli.audit_config.as_deref(), true).expect("otlp only"),
                SinkSelection::OtlpOnly,
                "BUGWARDEN_AUDIT_CONFIG=none must select the fileless sink"
            );
            assert!(
                select_sinks(cli.audit_config.as_deref(), false).is_err(),
                "`none` with no OTLP endpoint must refuse startup, never run sinkless"
            );
            // The command line wins over the environment, as
            // everywhere.
            let cli = parse(&["--audit-config", "/from/cli.toml"]).expect("the flag parses");
            assert_eq!(
                cli.audit_config.as_deref(),
                Some(Path::new("/from/cli.toml"))
            );
        }
        // Absence is not `none`: with an endpoint configured the
        // server demands an explicit file decision, and with none it
        // audits nothing.
        "audit-absent" => {
            let cli = parse(&[]).expect("no variable parses");
            assert!(
                select_sinks(cli.audit_config.as_deref(), true).is_err(),
                "an OTLP endpoint without a file decision must refuse startup"
            );
            assert_eq!(
                select_sinks(cli.audit_config.as_deref(), false).expect("no audit"),
                SinkSelection::NoAudit
            );
        }
        // The logs-specific endpoint alone turns export on, and is
        // used as given: a fleet that names only this variable
        // expects logs exported, and reading only the general one
        // would leave it silently off.
        "otel-logs-endpoint" => {
            let cfg = otel::resolve(&OtelEnv::from_env())
                .expect("a logs endpoint resolves")
                .expect("a logs endpoint alone means export is on");
            assert_eq!(cfg.service_name(), "bugwarden");
        }
        _ => bool_child(case),
    }
}

/// The `bool:<variable>:<index>` child: the parent set exactly that
/// variable to `BOOL_VALUES[index]`; print what parsing made of it —
/// the flag's value, or the usage error clap refused it with — for
/// the parent's parity comparison.
fn bool_child(case: &str) {
    let mut parts = case.split(':');
    assert_eq!(parts.next(), Some("bool"), "unknown child case {case:?}");
    let var = parts.next().expect("a bool case names its variable");
    let index: usize = parts
        .next()
        .expect("a bool case names its value index")
        .parse()
        .expect("the value index is a number");
    assert!(parts.next().is_none(), "unknown child case {case:?}");
    assert_eq!(
        std::env::var(var).as_deref(),
        Ok(BOOL_VALUES[index]),
        "the parent must set {var} before spawning"
    );
    let outcome = parse(&[])
        .map(|cli| match var {
            "BUGZILLA_USE_AUTH_HEADER" => cli.use_auth_header,
            "MCP_READ_ONLY" => cli.read_only,
            other => panic!("unknown bool variable {other:?}"),
        })
        .map_err(|e| e.kind());
    println!("OUTCOME {outcome:?}");
}

/// One bool-flag child run, returning the outcome line it printed.
fn bool_outcome(var: &str, index: usize, value: &str) -> String {
    let stdout = child_case::run_child(
        CHILD_TEST,
        CHILD_VAR,
        &format!("bool:{var}:{index}"),
        scrub_env::AMBIENT_VARS,
        &[(var, value)],
    );
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("OUTCOME "))
        .unwrap_or_else(|| panic!("the bool child must print its outcome: {stdout}"))
        .to_owned()
}

#[test]
fn every_flag_is_settable_from_the_environment() {
    if let Ok(case) = std::env::var(CHILD_VAR) {
        return child(&case);
    }

    // This binary now spawns children, so it runs the scrub walker
    // itself like every other spawning binary: the scrub below is
    // what keeps an ambient value from deciding a case.
    scrub_env::assert_the_scrub_list_covers_every_environment_fallback(
        scrub_env::AMBIENT_VARS,
        scrub_env::HTTP_TOKEN_VARS,
    );

    // Each case: the variables the parent sets on the child, with
    // every ambient variable removed first. A case with no pairs is
    // the absence row — set-but-empty is its own case, never a
    // removal the child performs.
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "hosts-list",
            &[("MCP_ALLOWED_HOSTS", "a.example:8000, b.example")],
        ),
        ("hosts-space-typo", &[("MCP_ALLOWED_HOSTS", "a b.example")]),
        ("hosts-empty", &[("MCP_ALLOWED_HOSTS", "")]),
        ("hosts-cli-wins", &[("MCP_ALLOWED_HOSTS", "env.example")]),
        ("otel-off", &[]),
        (
            "otel-endpoint",
            &[
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT",
                    "http://collector.example:4318",
                ),
                ("OTEL_SERVICE_NAME", "bugwarden-edge"),
            ],
        ),
        (
            "otel-endpoint-empty",
            &[("OTEL_EXPORTER_OTLP_ENDPOINT", "")],
        ),
        (
            "otel-protocol-grpc-no-endpoint",
            &[("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")],
        ),
        (
            "otel-protocol-grpc",
            &[
                ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
                (
                    "OTEL_EXPORTER_OTLP_ENDPOINT",
                    "http://collector.example:4318",
                ),
            ],
        ),
        (
            "audit-path",
            &[("BUGWARDEN_AUDIT_CONFIG", "/etc/bugwarden/audit.toml")],
        ),
        ("audit-none", &[("BUGWARDEN_AUDIT_CONFIG", "none")]),
        ("audit-absent", &[]),
        (
            "otel-logs-endpoint",
            &[(
                "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
                "http://collector.example:4318/otlp/v1/logs",
            )],
        ),
    ];
    for (case, set) in cases {
        child_case::run_child(CHILD_TEST, CHILD_VAR, case, scrub_env::AMBIENT_VARS, set);
    }

    // BUGZILLA_USE_AUTH_HEADER is read, and read exactly as
    // MCP_READ_ONLY is: clap's bool flags take the literal `true` or
    // `false` from an environment variable and make everything else a
    // usage error. Compared value for value across two children per
    // spelling, with the `true`/`false` anchors so parity cannot pass
    // on two flags that are both unset.
    for (index, value) in BOOL_VALUES.iter().enumerate() {
        let auth = bool_outcome("BUGZILLA_USE_AUTH_HEADER", index, value);
        let read_only = bool_outcome("MCP_READ_ONLY", index, value);
        assert_eq!(
            auth, read_only,
            "BUGZILLA_USE_AUTH_HEADER={value:?} must be read exactly like MCP_READ_ONLY"
        );
        match *value {
            "true" => assert_eq!(
                auth, "Ok(true)",
                "BUGZILLA_USE_AUTH_HEADER=true must select the Authorization header"
            ),
            "false" => assert_eq!(auth, "Ok(false)"),
            _ => {}
        }
    }
}

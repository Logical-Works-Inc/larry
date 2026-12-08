//! The first user's journey through the shipped `larry` binary (larry#228): the
//! help he reads before he knows a subcommand, the refusal he gets when a task
//! document carries `acceptance` in the other door's shape, and the route error
//! that names its field once.
//!
//! Source: POSIX exit status (0 for a request answered, 1 for a refusal) and the
//! executor's own task document, which reads `acceptance` as argv arrays
//! (larry#85). Every case starts the real binary with a cleared environment, so
//! no developer variable reaches it and no case makes a paid model call.
//! Requirement proved: `larry help`, `--help` and `-h` exit 0 and print every
//! subcommand with the `LARRY_*` variables it reads; a wrong-typed `acceptance`
//! names the argv-array form with an example; `route add` errors carry one
//! `route` word. The MCP door's own form is proved in `tests/mcp_stdio_journey.rs`.

#[path = "support/coverage.rs"]
mod coverage;
#[path = "support/deadline.rs"]
mod deadline;
#[path = "support/journal_key.rs"]
mod journal_key;
#[path = "support/larry_cli.rs"]
mod larry_cli;
#[path = "support/larry_guard.rs"]
mod larry_guard;
#[path = "support/ps.rs"]
mod ps;
#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::error::Error;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

use deadline::await_event;
use larry_cli::{spawn_larry_args, spawn_larry_on, stderr_of};
use temp_dir::TempDir;

/// What every journey returns.
type TestResult = Result<(), Box<dyn Error>>;

/// Every subcommand the binary dispatches, as its arms name them (larry#228).
/// A new arm that help forgets fails `help_lists_every_subcommand_with_its_env`.
const SUBCOMMANDS: [&str; 15] = [
    "help", "mcp", "acp", "run", "model", "exec", "verify", "key", "route", "limits", "floor",
    "withdraw", "task", "code", "serve",
];

/// The repository's own gates are `cargo nextest` tests, not words a consumer runs
/// (Director 2026-12-02, larry#903): help names none and the dispatcher refuses each.
const REPOSITORY_GATES: [&str; 5] = ["eval", "governance", "tracker", "mascot", "mutants"];

/// The `LARRY_*` variables a user must be able to find in help: one per command
/// that reads one, and the two wildcards the executor and the routes use.
const VARIABLES: [&str; 11] = [
    "LARRY_STATE_DIR",
    "LARRY_POLICY",
    "LARRY_EXEC_TIMEOUT_MS",
    "LARRY_FENCE_CONTROL",
    "LARRY_MODEL_URL",
    "LARRY_MODEL_KEY",
    "LARRY_RECEIPT_KEY",
    "LARRY_SERVE_ADDR",
    "LARRY_SERVE_TLS_CERT",
    "LARRY_SERVE_TLS_KEY",
    "LARRY_KEY_*",
];

/// The first word of each help line indented by two spaces, in order.
fn help_rows(help: &str) -> Vec<&str> {
    help.lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter_map(|rest| rest.split_once(' ').map(|(name, _)| name))
        .collect()
}

/// `help`, `--help` and `-h` each exit 0 and print every subcommand once with
/// the `LARRY_*` variables it reads.
#[test]
fn help_lists_every_subcommand_with_its_env() -> TestResult {
    for spelling in ["help", "--help", "-h"] {
        let output = spawn_larry_args(&[spelling], &[], b"")?.wait_with_output()?;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{spelling} exits 0: {}",
            stderr_of(&output)
        );
        assert!(
            output.stderr.is_empty(),
            "{spelling} writes nothing to stderr: {output:?}"
        );
        let help = String::from_utf8(output.stdout)?;
        let rows = help_rows(&help);
        for name in SUBCOMMANDS {
            assert!(
                rows.contains(&name),
                "{spelling} names {name} on its own line: {help}"
            );
        }
        for variable in VARIABLES {
            assert!(
                help.contains(variable),
                "{spelling} names {variable}: {help}"
            );
        }
        // No setting opens a plaintext bind off loopback (larry#728).
        assert!(
            !help.contains("LARRY_SERVE_PLAINTEXT"),
            "{spelling} offers no plaintext opt-in: {help}"
        );
        for line in help.lines().filter(|line| line.starts_with("  ")) {
            assert!(
                line.contains("(env: "),
                "every subcommand line names its env: {line}"
            );
        }
    }
    Ok(())
}

/// The repository's gates are tests the suite runs, never subcommands a consumer
/// reads (Director 2026-12-02, larry#903): `larry help` names none of them and
/// each word is refused as unknown, with nothing on standard output.
#[test]
fn the_repository_gates_are_tests_not_commands() -> TestResult {
    let help = spawn_larry_args(&["help"], &[], b"")?.wait_with_output()?;
    let help = String::from_utf8(help.stdout)?;
    let rows = help_rows(&help);
    for word in REPOSITORY_GATES {
        assert!(!rows.contains(&word), "help names no {word}: {help}");
        let output = spawn_larry_args(&[word], &[], b"")?.wait_with_output()?;
        assert_eq!(output.status.code(), Some(1), "{word} is not a command");
        assert!(output.stdout.is_empty(), "{word} runs nothing");
        assert!(
            stderr_of(&output).contains("unknown arguments"),
            "{word} is refused as unknown: {}",
            stderr_of(&output)
        );
    }
    Ok(())
}

/// Every door that runs a task reads the host's journal key, so bare `larry`
/// and each of those words name the variable that moves it (larry#487).
#[test]
fn help_names_the_journal_key_file_for_every_door_that_runs_a_task() -> TestResult {
    let output = spawn_larry_args(&["help"], &[], b"")?.wait_with_output()?;
    let help = String::from_utf8(output.stdout)?;
    let named = |opening: &str| {
        help.lines()
            .find(|line| line.trim_start().starts_with(opening))
            .is_some_and(|line| line.contains("LARRY_JOURNAL_KEY_FILE"))
    };
    for opening in ["(env:", "mcp ", "acp ", "exec ", "run "] {
        assert!(named(opening), "the {opening} line names the file: {help}");
    }
    for opening in ["model ", "verify ", "serve "] {
        assert!(!named(opening), "{opening} reads no journal: {help}");
    }
    Ok(())
}

/// An argument that is no subcommand exits 1 and points at help, so a
/// first-time user with a typo is never left without a next step.
#[test]
fn an_unknown_word_is_refused_and_names_help() -> TestResult {
    let output = spawn_larry_args(&["nonsense"], &[], b"")?.wait_with_output()?;
    assert_eq!(output.status.code(), Some(1), "a refusal exits 1");
    let stderr = stderr_of(&output);
    assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
    assert!(
        stderr.contains("larry help"),
        "the refusal names `larry help`: {stderr:?}"
    );
    Ok(())
}

/// A listed word followed by an argument that word does not take exits 1 with
/// the one refusal line, and runs nothing: the dispatcher finds the word's row
/// in the help table and that row's handler owns its arity (larry#295).
#[test]
fn a_listed_word_with_arguments_it_does_not_take_is_refused() -> TestResult {
    let cases: [&[&str]; 8] = [
        &["mcp", "--extra"],
        &["acp", "--extra"],
        &["model", "--extra"],
        &["exec", "--extra"],
        &["verify", "--extra"],
        &["key", "--extra"],
        &["serve", "--extra"],
        &["serve", "key", "t1", "--extra"],
    ];
    for words in cases {
        let output = spawn_larry_args(words, &[], b"")?.wait_with_output()?;
        assert_eq!(
            output.status.code(),
            Some(1),
            "a refusal exits 1: {words:?}"
        );
        let stderr = stderr_of(&output);
        assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
        assert!(
            stderr.contains("larry help"),
            "the refusal names `larry help`: {stderr:?}"
        );
        assert!(output.stdout.is_empty(), "nothing ran: {words:?}");
    }
    Ok(())
}

/// `larry route remove` on an id no route has is refused with the `route` word
/// first and the id named, like every other route refusal (larry#295).
#[test]
fn route_remove_of_an_unknown_id_names_route() -> TestResult {
    let state = TempDir::new()?;
    let output = spawn_larry_args(
        &["route", "remove", "r9"],
        &[("LARRY_STATE_DIR", state.path().as_os_str())],
        b"",
    )?
    .wait_with_output()?;
    assert_eq!(output.status.code(), Some(1), "a refusal exits 1");
    let stderr = stderr_of(&output);
    assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
    assert!(
        stderr.starts_with("route: "),
        "the refusal says route first: {stderr:?}"
    );
    assert!(
        stderr.contains("r9"),
        "the refusal names the id: {stderr:?}"
    );
    assert_eq!(
        stderr.matches("route").count(),
        2,
        "`route` once as the prefix and once in the cause: {stderr:?}"
    );
    Ok(())
}

/// `larry route` usage refusals print the synopsis once, and every
/// subcommand's refusal is exactly one stderr line ending in one newline with
/// nothing on stdout (larry#543). A doubled synopsis or a missing newline
/// joins the next shell line to the refusal.
#[test]
fn route_usage_ends_with_one_newline() -> TestResult {
    use std::ffi::OsStr;

    /// The synopsis every route usage refusal ends with, as
    /// `executor::routes` prints it.
    const SYNOPSIS: &str = "usage: larry route add <id> --url <url> --model <model> --key-env <LARRY_KEY_NAME> --residency <CC> [--kind <openai-chat|anthropic-messages|openai-responses>] [--temperature <t>] [--request-bytes <n>] [--prompt <template>] [--describe <text>] [--default] | residency <CC,...> | residency --clear | price <id> --in <dollars> --out <dollars> | list [--json] | remove <id> | default <id> | resolve [<id>]";
    /// The refusal for arguments no row of the help table describes.
    const UNKNOWN: &str = "larry: unknown arguments; run `larry help` for every subcommand and its LARRY_* variables\n";

    /// Runs `larry <words>` and asserts the exact refusal bytes: exit 1,
    /// nothing on stdout, `expected` on stderr.
    fn check(words: &[&str], env: &[(&str, &OsStr)], expected: &str) -> TestResult {
        let output = spawn_larry_args(words, env, b"")?.wait_with_output()?;
        assert_eq!(output.status.code(), Some(1), "{words:?} exits 1");
        assert!(
            output.stdout.is_empty(),
            "{words:?} prints nothing on stdout: {:?}",
            output.stdout
        );
        let stderr = stderr_of(&output);
        assert_eq!(
            stderr, expected,
            "{words:?} prints exactly one line ending in one newline"
        );
        Ok(())
    }

    let state = TempDir::new()?;
    let state_env = [("LARRY_STATE_DIR", state.path().as_os_str())];
    // The route refusals: the usage synopsis once with its reason, the price
    // refusal, and the unknown id, each exactly one line.
    let bogus = format!("route: not a route command; {SYNOPSIS}\n");
    check(&["route", "bogus"], &state_env, &bogus)?;
    assert_eq!(
        bogus.matches("usage: larry route").count(),
        1,
        "the synopsis appears once"
    );
    check(
        &["route", "price", "r1", "--in", "-1", "--out", "1"],
        &state_env,
        "route price --in must be dollars per million tokens like 0.30, at most 10000\n",
    )?;
    check(
        &["route", "price", "nope", "--in", "1", "--out", "1"],
        &state_env,
        "route: no route has the id nope\n",
    )?;
    check(
        &["route", "add", "main", "--kind", "bogus"],
        &state_env,
        "route kind must be one of openai-chat, anthropic-messages, openai-responses\n",
    )?;
    // One refusal from every other subcommand that prints one.
    check(&["nonsense"], &[], UNKNOWN)?;
    for words in [
        vec!["mcp", "--extra"],
        vec!["acp", "--extra"],
        vec!["model", "--extra"],
        vec!["exec", "--extra"],
        vec!["verify", "--extra"],
        vec!["key", "--extra"],
        vec!["serve", "--extra"],
        vec!["serve", "key", "t1", "--extra"],
    ] {
        check(&words, &[], UNKNOWN)?;
    }
    Ok(())
}

/// `larry exec` reads `acceptance` as argv arrays. A document that sends a
/// string, a bare string per command, or a non-string item is refused with the
/// form and an example, never with a bare "wrong type" (larry#228).
#[test]
fn exec_a_wrong_typed_acceptance_names_argv_arrays() -> TestResult {
    let state = TempDir::new()?;
    // The repository path is the test's own temp directory: no document that reaches
    // further than the parser ever names a host path.
    let repo = state.path().display();
    let malformed = [
        format!(r#"{{"repo":"{repo}","base":"HEAD","acceptance":"run"}}"#),
        format!(r#"{{"repo":"{repo}","base":"HEAD","acceptance":["run"]}}"#),
        format!(r#"{{"repo":"{repo}","base":"HEAD","acceptance":[["ok"],7]}}"#),
    ];
    for task in malformed {
        let output = spawn_larry_args(
            &["exec"],
            &[("LARRY_STATE_DIR", state.path().as_os_str())],
            task.as_bytes(),
        )?
        .wait_with_output()?;
        assert_eq!(output.status.code(), Some(1), "a refusal exits 1: {task}");
        let stderr = stderr_of(&output);
        assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
        assert!(
            stderr.contains("argv arrays"),
            "the refusal names the expected form: {stderr:?}"
        );
        assert!(
            stderr.contains(r#"[["true"]]"#),
            "the refusal shows an example: {stderr:?}"
        );
    }
    Ok(())
}

/// `route add` errors name the field once: the route check already says
/// `route`, so the CLI adds no second prefix (larry#228).
#[test]
fn route_add_errors_name_the_field_once() -> TestResult {
    let state = TempDir::new()?;
    // larry#295: the reserved id `env` is a field refusal too, and says `route` once.
    let cases: [(&str, &str, &str); 3] = [
        ("r1", "bad", "route key-env must name a variable"),
        (
            "r1",
            "OTHER_KEY",
            "route key-env must start with LARRY_KEY_",
        ),
        ("env", "LARRY_KEY_ROUTE", "route id env is reserved"),
    ];
    for (id, key_env, expected) in cases {
        let output = spawn_larry_args(
            &[
                "route",
                "add",
                id,
                "--url",
                "https://gateway.test:8443/v1",
                "--model",
                "model-1",
                "--key-env",
                key_env,
                "--residency",
                "CA",
            ],
            &[("LARRY_STATE_DIR", state.path().as_os_str())],
            b"",
        )?
        .wait_with_output()?;
        assert_eq!(
            output.status.code(),
            Some(1),
            "a refusal exits 1: {key_env}"
        );
        let stderr = stderr_of(&output);
        assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
        assert!(
            stderr.contains(expected),
            "the refusal names the field once: {stderr:?}"
        );
        assert_eq!(
            stderr.matches("route").count(),
            1,
            "the refusal carries one `route` word: {stderr:?}"
        );
    }
    Ok(())
}

/// Bare `larry` is the terminal frontend, so a standard input that is no terminal
/// (a file, `/dev/null`, a pipe) is refused at once with one typed line, and
/// nothing is painted. Source: POSIX `isatty(3)`; larry#573, where orphans spun on
/// an input no person could answer.
#[test]
fn a_bare_larry_without_a_terminal_is_refused() -> TestResult {
    let state = TempDir::new()?;
    let script = state.path().join("keys");
    std::fs::write(&script, "write hello.txt\r")?;
    let inputs = [
        ("a regular file", Stdio::from(File::open(&script)?)),
        ("/dev/null", Stdio::null()),
        ("a pipe", Stdio::piped()),
    ];
    for (what, input) in inputs {
        let mut child = spawn_larry_on(&[], &[], input)?;
        await_event(&format!("bare larry on {what} exits"), || {
            Ok(child.try_wait()?)
        })?;
        let output = child.wait_with_output()?;
        assert_eq!(output.status.code(), Some(1), "{what}: a refusal exits 1");
        let stderr = stderr_of(&output);
        assert_eq!(stderr.lines().count(), 1, "{what}: one line: {stderr:?}");
        assert!(
            stderr.contains("standard input is not a terminal"),
            "{what}: the refusal names the cause: {stderr:?}"
        );
        assert!(output.stdout.is_empty(), "{what}: nothing is painted");
    }
    Ok(())
}

/// A journey that gives up mid-run drops its child guard: the server it was
/// talking to is killed and reaped, so no `larry` outlives the test (larry#573;
/// POSIX `kill(2)` and `wait(2)`).
#[test]
fn a_dropped_larry_guard_leaves_no_orphan() -> TestResult {
    let mut child = spawn_larry_on(&["mcp"], &[], Stdio::piped())?;
    let stdin = child.stdin.as_mut().ok_or("no stdin pipe")?;
    stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")?;
    stdin.flush()?;
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let mut reply = String::new();
    BufReader::new(stdout).read_line(&mut reply)?;
    assert!(reply.contains("jsonrpc"), "the server answers: {reply:?}");
    let pid = child.id().to_string();
    assert!(
        ps::sample(&pid).is_some(),
        "larry {pid} runs before the drop"
    );
    drop(child);
    assert!(
        ps::sample(&pid).is_none(),
        "larry {pid} is gone with its guard"
    );
    Ok(())
}

/// The `serve` verbs are their own launcher module and the code map names it, so a change
/// to them is found where the map says (size law, Director 2026-10-10; ADR 0054).
#[test]
fn the_codebook_names_the_serve_launcher_module() -> TestResult {
    let module = "src/bin/larry/serve_cli.rs";
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join(module))?;
    assert!(
        source.contains("fn run_serve"),
        "{module} owns the serve verbs"
    );
    // The code map is the CODEBOOK.md index over one part per organ (ADR 0205).
    let launcher = std::fs::read_to_string(root.join("docs/codebook/launcher.md"))?;
    assert!(
        launcher.contains(module),
        "the launcher part of the code map names {module}"
    );
    let serve = std::fs::read_to_string(root.join("docs/codebook/serve.md"))?;
    assert!(
        serve.contains("`serve::tls`") && serve.contains("App::serve_tls"),
        "the serve part names the TLS load the serve verbs hand to the estate's edge (larry#930)"
    );
    // The TLS decision is ADR 0264: main holds 0259 for the library name (larry#872), and the
    // deleted front is named nowhere in the map.
    assert!(
        serve.contains("larry#930, ADR 0264") && !serve.contains("larry#930, ADR 0259"),
        "the serve part cites the estate TLS decision under its own number"
    );
    assert!(
        !serve.contains("`serve::front`"),
        "the deleted front is not in the map"
    );
    Ok(())
}

/// Each `serve` verb runs only under its own word: `key` issues, `revoke` revokes and
/// `provision` records a root. Every near miss of a verb (one letter dropped, upper case,
/// a trailing letter) is refused with nothing written (larry#88, ADR 0054; POSIX exit status).
#[test]
fn each_serve_verb_runs_only_under_its_own_word() -> TestResult {
    let state = TempDir::new()?;
    let env = [("LARRY_STATE_DIR", state.path().as_os_str())];
    let serve = |verb: &str, operand: &str| spawn_larry_args(&["serve", verb, operand], &env, b"");

    for verb in ["key", "revoke", "provision"] {
        let mut near: Vec<String> = (0..verb.len())
            .map(|dropped| {
                let kept = verb.char_indices().filter(|&(at, _)| at != dropped);
                kept.map(|(_, letter)| letter).collect()
            })
            .collect();
        near.extend([verb.to_uppercase(), format!("{verb}s")]);
        for word in near {
            let output = serve(&word, "t1")?.wait_with_output()?;
            assert_eq!(output.status.code(), Some(1), "{word:?} is refused");
            assert!(
                stderr_of(&output).contains("unknown arguments"),
                "{word:?} is no verb: {}",
                stderr_of(&output)
            );
            assert!(output.stdout.is_empty(), "{word:?} prints nothing");
        }
    }
    assert_eq!(
        std::fs::read_dir(state.path())?.count(),
        0,
        "a refused word writes nothing"
    );

    let issued = serve("key", "t1")?.wait_with_output()?;
    assert_eq!(issued.status.code(), Some(0), "{}", stderr_of(&issued));
    let issued = String::from_utf8(issued.stdout)?;
    assert!(issued.contains("shown"), "`key` issues: {issued}");
    let revoked = serve("revoke", "t1")?.wait_with_output()?;
    assert_eq!(revoked.status.code(), Some(0), "{}", stderr_of(&revoked));
    let revoked = String::from_utf8(revoked.stdout)?;
    assert!(
        revoked.contains("takes_effect"),
        "`revoke` revokes: {revoked}"
    );
    let provision = serve("provision", "/")?.wait_with_output()?;
    assert_eq!(provision.status.code(), Some(1), "no policy is a refusal");
    assert!(
        stderr_of(&provision).contains("LARRY_POLICY"),
        "`provision` asks for the policy it records: {}",
        stderr_of(&provision)
    );
    Ok(())
}

/// More arguments than the command line takes is a typed refusal naming the bound,
/// never a silent truncation (larry#338).
#[test]
fn more_arguments_than_the_bound_is_refused() -> TestResult {
    let bound = 32_usize;
    let mut words: Vec<&str> = vec!["help"];
    words.extend(std::iter::repeat_n("unused", bound));
    let output = spawn_larry_args(&words, &[], b"")?.wait_with_output()?;
    assert_eq!(
        output.status.code(),
        Some(1),
        "one argument past the bound is a refusal"
    );
    let stderr = stderr_of(&output);
    assert_eq!(stderr.lines().count(), 1, "one refusal line: {stderr:?}");
    assert!(
        stderr.contains(&bound.to_string()),
        "the refusal names the bound: {stderr:?}"
    );
    assert!(output.stdout.is_empty(), "nothing runs past the bound");
    // At the bound itself the word still runs: the refusal starts one past it.
    let mut at_bound: Vec<&str> = vec!["help"];
    at_bound.extend(std::iter::repeat_n("unused", bound - 1));
    let output = spawn_larry_args(&at_bound, &[], b"")?.wait_with_output()?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "the bound is admitted: {}",
        stderr_of(&output)
    );
    assert!(!output.stdout.is_empty(), "help prints at the bound");
    Ok(())
}

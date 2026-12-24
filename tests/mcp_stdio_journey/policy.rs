use super::accepted::{check_accepted, check_model_side};
use super::mcp_task::{self, briefed, connected, operator, submit, verify_offline};
use super::*;

/// Seeds the submitted-task journey runs, each twice.
const TASK_SEEDS: u64 = 8;

/// What one accepted run left: the model trace, the sealed diff, the wall time.
struct Run {
    /// The mock endpoint's trace hash.
    trace: String,
    /// The sealed diff.
    diff: String,
    /// Wall time of the `tools/call`, request to reply.
    took: Duration,
}

/// One accepted submitted task on a fresh origin under seed `seed`, in the state
/// directory `state`: that directory is the tenant, and the prompt names its cache
/// partition (larry#230), so two runs that must replay one model trace share it.
fn accepted_run(seed: u64, state: &Path) -> TestResult<Run> {
    let (_, origin) = origin::fixture()?;
    mcp_task::provision(state, origin.path())?;
    mock_model::run(Config::seeded(seed), |handle: &Handle| -> TestResult<Run> {
        let mut session = connected(&operator(state, handle.addr(), &[]))?;
        let task = briefed(
            origin.path(),
            &["README", "src/new.rs"],
            &["test -s src/new.rs", "test -s README"],
        );
        let started = Instant::now();
        let result = submit(&mut session, &task)?;
        let took = started.elapsed();
        let diff = check_accepted(seed, &result)?;
        check_model_side(seed, handle)?;
        let report = result.at("/structuredContent/report")?;
        let (code, verdict) = verify_offline(state, report)?;
        assert_eq!(
            code,
            Some(0),
            "seed {seed}: the receipt verifies offline as accepted"
        );
        assert_eq!(
            *verdict.at("/task_id")?,
            *report.at("/task_id")?,
            "seed {seed}: the verdict names the task"
        );
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(Run {
            trace: handle.trace_hash(),
            diff,
            took,
        })
    })
}

/// Submits `task` with `script` faults and `extra` settings on a fresh state directory;
/// returns the failed result's code and message and the completions served.
fn refused_with(
    task: &Value,
    script: Vec<Option<Fault>>,
    extra: &[(&'static str, &str)],
) -> TestResult<(String, String, u64)> {
    let state = origin::TempDir::new()?;
    let repo = task
        .at("/repo")?
        .as_str()
        .ok_or("MCP task repository is text")?;
    mcp_task::provision(state.path(), Path::new(repo))?;
    let config = Config {
        script,
        ..Config::seeded(21)
    };
    let outcome = mock_model::run(
        config,
        |handle: &Handle| -> TestResult<(String, String, u64)> {
            let mut session = connected(&operator(state.path(), handle.addr(), extra))?;
            let result = submit(&mut session, task)?;
            handle.release_delayed();
            assert!(
                result.at("/structuredContent")?.get("report").is_none(),
                "a refusal seals nothing: {result}"
            );
            let (code, message) = failure_of(&result)?;
            assert_eq!(session.finish()?.code(), Some(0), "clean exit");
            Ok((code, message, handle.served()))
        },
    )?;
    assert_eq!(
        workspaces(state.path())?,
        0,
        "a refused task leaves no workspace behind"
    );
    Ok(outcome)
}

/// A gateway that answers 502, rate-limits, refuses with 401, never answers, or sends a reply
/// that is cut, filtered or empty refuses `task` with the planner told why, no terminal control
/// in the reason, nothing sealed, and one attempt made.
fn every_model_fault_refuses_the_task(task: &Value) -> TestResult<()> {
    let once = [("LARRY_MODEL_ATTEMPTS", "1")];
    let faults = [
        (Fault::ServerError { status: 502 }, "status 502"),
        (
            Fault::RateLimit {
                retry_after_secs: 30,
            },
            "retry after 30s",
        ),
        (Fault::HostileRefusal { status: 401 }, "status 401"),
        // larry#396: a reply cut at the token limit, stopped by a filter or empty.
        (Fault::Finish { reason: "length" }, "length"),
        (
            Fault::Finish {
                reason: "content_filter",
            },
            "content_filter",
        ),
        (Fault::EmptyContent, "empty"),
        // larry#513: a reply cut with no reason is no finished file either.
        (Fault::Finish { reason: "" }, "absent"),
    ];
    for (fault, needle) in faults {
        let (code, message, served) = refused_with(task, vec![Some(fault)], &once)?;
        assert_eq!(code, "task_refused", "{fault:?} refuses the task");
        assert!(
            message.contains(needle),
            "{fault:?}: the planner sees why: {message:.160}"
        );
        assert!(
            !message.chars().any(char::is_control),
            "{fault:?}: no terminal control reaches the planner"
        );
        assert_eq!(served, 1, "{fault:?}: one attempt was configured");
    }
    let slow = [("LARRY_MODEL_TIMEOUT_MS", "200")];
    let (code, message, _) = refused_with(task, vec![Some(Fault::Delay)], &slow)?;
    assert_eq!(
        (code.as_str(), message.contains("timed out")),
        ("task_refused", true),
        "{message}"
    );
    Ok(())
}

/// larry#123: one task over MCP against the mock model, its receipt verified,
/// for 8 seeds, each replayed to the same model trace and the same diff.
#[test]
fn a_submitted_task_runs_against_the_mock_model_and_its_receipt_verifies() -> TestResult<()> {
    let mut samples: Vec<Duration> = Vec::new();
    for seed in 0..TASK_SEEDS {
        let state = origin::TempDir::new()?;
        let first = accepted_run(seed, state.path())?;
        let again = accepted_run(seed, state.path())?;
        assert_eq!(
            first.trace, again.trace,
            "seed {seed}: one seed, one model trace"
        );
        assert_eq!(
            first.diff, again.diff,
            "seed {seed}: one seed, one sealed diff"
        );
        samples.push(first.took);
        samples.push(again.took);
    }
    samples.sort_unstable();
    let micros: Vec<u128> = samples.iter().map(Duration::as_micros).collect();
    let line = format!(
        "mcp submitted task (clone, 2 completions, 2 commands, seal): n={} p50={}us p95={}us p99={}us\n",
        micros.len(),
        percentile(&micros, 50)?,
        percentile(&micros, 95)?,
        percentile(&micros, 99)?
    );
    std::io::stderr().lock().write_all(line.as_bytes())?;
    Ok(())
}

/// larry#123, forge#158: a rejected run, every model fault, a symlink escape, a
/// missing model key and a bad repository are failed tool results, never success.
#[test]
fn a_rejected_or_refused_task_is_a_failed_tool_result_never_success() -> TestResult<()> {
    let (state, origin) = origin::fixture()?;
    let files = ["README"];
    let rejected = mock_model::run(Config::seeded(20), |handle: &Handle| -> TestResult<Value> {
        let mut session = connected(&operator(state.path(), handle.addr(), &[]))?;
        let result = submit(&mut session, &briefed(origin.path(), &files, &["exit 3"]))?;
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(result)
    })?;
    let (code, _) = failure_of(&rejected)?;
    assert_eq!(code, "task_rejected", "a failing command is a rejected run");
    let report = rejected.at("/structuredContent/report")?;
    assert_eq!(report["accepted"], false, "sealed as rejected");
    assert_eq!(
        verify_offline(state.path(), report)?.0,
        Some(2),
        "its receipt verifies as rejected"
    );

    let task = briefed(origin.path(), &files, &["true"]);
    every_model_fault_refuses_the_task(&task)?;

    // A zero-wait retry goes ahead, and a padded OpenRouter reply still parses.
    let flaky = Config {
        script: vec![
            Some(Fault::ServerError { status: 503 }),
            Some(Fault::PaddedDone),
        ],
        ..Config::seeded(22)
    };
    let retried = origin::TempDir::new()?;
    mcp_task::provision(retried.path(), origin.path())?;
    mock_model::run(flaky, |handle: &Handle| -> TestResult<()> {
        let mut session = connected(&operator(retried.path(), handle.addr(), &[]))?;
        let result = submit(&mut session, &task)?;
        assert_eq!(
            *result.at("/isError")?,
            false,
            "a 503 then a padded reply is accepted: {result}"
        );
        assert_eq!(handle.served(), 2, "the 503 was retried once");
        assert_eq!(session.finish()?.code(), Some(0), "clean exit");
        Ok(())
    })?;

    // A symlink the origin carries is never written through.
    let outside = origin::TempDir::new()?;
    std::os::unix::fs::symlink(outside.path(), origin.path().join("escape"))?;
    origin::commit_all(origin.path(), "add a symlink")?;
    let escape = briefed(origin.path(), &["escape/x.rs"], &["true"]);
    let (code, message, served) = refused_with(&escape, Vec::new(), &[])?;
    assert_eq!(code, "task_refused", "a symlink escape is refused");
    assert!(
        message.contains("symlink"),
        "the planner sees why: {message}"
    );
    assert_eq!(served, 0, "the model is never asked");
    assert_eq!(
        fs::read_dir(outside.path())?.count(),
        0,
        "nothing was written outside the clone"
    );

    // No model key: the executor is not connected; a non-repository is refused.
    let keyless = origin::TempDir::new()?;
    mcp_task::provision(keyless.path(), origin.path())?;
    let mut session = connected(&[("LARRY_STATE_DIR", keyless.path().as_os_str().to_owned())])?;
    let (code, message) = failure_of(&submit(&mut session, &task)?)?;
    assert_eq!(code, "executor_not_connected", "no key, no executor");
    assert!(
        message.contains("LARRY_MODEL_KEY"),
        "the message names the variable: {message}"
    );
    assert_eq!(session.finish()?.code(), Some(0), "clean exit");
    let empty = origin::TempDir::new()?;
    let (code, message, served) =
        refused_with(&briefed(empty.path(), &files, &["true"]), Vec::new(), &[])?;
    assert_eq!(
        (code.as_str(), served),
        ("task_refused", 0),
        "a non-repository is refused before the model"
    );
    assert!(message.contains("could not clone"), "{message}");
    Ok(())
}

//! The mutants verdict's shared case builders (larry#565): one generated or hostile run,
//! its artifacts, job list and settings, and the library verdict that judges them. Both
//! `tests/mutants_verdict_journey.rs` (the generated-fault suite) and
//! `tests/mutants_hostile_journey.rs` (the hostile-shape and boundary suite) build every
//! case here, so the builders have one home. Source: GitHub's `workflow_run` jobs API and
//! cargo-mutants 27.1.0's `outcomes.json` and `--list --json` shapes; the lane's rule is
//! ADR 0098 (larry#387). The verdict is a `cargo nextest` test's library call, never a
//! `larry` subcommand (Director 2026-12-02, larry#903).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Failures propagate instead of panicking.
pub(crate) type Check<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The text of a file under the repository root.
pub(crate) fn read(relative: &str) -> Check<String> {
    Ok(fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(relative),
    )?)
}

/// The exit status of a library verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exit(i32);

impl Exit {
    /// Whether the lane passed.
    pub(crate) const fn success(self) -> bool {
        self.0 == 0
    }

    /// The status the `larry mutants verdict` command exited with: 0 pass, 2 under the floor
    /// or judged apart, 1 fail closed.
    pub(crate) const fn code(self) -> Option<i32> {
        if self.0 >= 0 { Some(self.0) } else { None }
    }
}

/// What the command printed and exited with, as the journeys assert it.
#[derive(Debug)]
pub(crate) struct Judged {
    /// The exit status the command had.
    pub(crate) status: Exit,
    /// Its standard output.
    pub(crate) stdout: Vec<u8>,
    /// Its standard error.
    pub(crate) stderr: Vec<u8>,
}

impl Judged {
    /// The result a library verdict produces: `Ok(true)` passes, `Ok(false)` fails under the
    /// floor, and a refusal fails closed with its one line on standard error.
    fn of(result: Result<bool, lgwks_larry::mutants::VerdictError>, stdout: Vec<u8>) -> Self {
        match result {
            Ok(true) => Self {
                status: Exit(0),
                stdout,
                stderr: Vec::new(),
            },
            Ok(false) => Self {
                status: Exit(2),
                stdout,
                stderr: Vec::new(),
            },
            Err(error) => Self {
                status: Exit(1),
                stdout,
                stderr: format!("{error}\n").into_bytes(),
            },
        }
    }
}

/// The four arguments a verdict reads.
pub(crate) fn arguments(settings: &Path, dir: &Path) -> [OsString; 4] {
    [
        OsString::from("verdict"),
        settings.into(),
        dir.join("artifacts").into(),
        dir.join("jobs.json").into(),
    ]
}

/// Judges `args` through the library, naming no run: a download under a page asks nothing.
pub(crate) fn judge_arguments(args: &[OsString]) -> Judged {
    let mut out = Vec::new();
    let result = lgwks_larry::mutants::run(args, &mut out);
    Judged::of(result, out)
}

/// The library verdict over the run written under `dir`.
pub(crate) fn judge(settings: &Path, dir: &Path) -> Check<Judged> {
    if settings.as_os_str().is_empty() || dir.as_os_str().is_empty() {
        return Err("a verdict needs a settings file and a run directory".into());
    }
    Ok(judge_arguments(&arguments(settings, dir)))
}

/// The library verdict over the run written under `dir`, with the judged run and its `gh`
/// named directly, so a test never writes `REPO` or `RUN_ID`.
pub(crate) fn judge_named(settings: &Path, dir: &Path, repo: &str, run: &str, gh: &Path) -> Judged {
    let Some(source) = lgwks_larry::mutants::Source::new(repo, run, gh) else {
        return Judged {
            status: Exit(1),
            stdout: Vec::new(),
            stderr:
                b"larry mutants verdict: REPO or RUN_ID does not name a judged run (fail closed)\n"
                    .to_vec(),
        };
    };
    let mut out = Vec::new();
    let result = lgwks_larry::mutants::run_with(&arguments(settings, dir), &mut out, Some(&source));
    Judged::of(result, out)
}

/// A setting the lane publishes, read from its own file.
pub(crate) fn published(text: &str, name: &str) -> Check<usize> {
    let prefix = format!("{name}: ");
    let value = text
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(prefix.as_str()))
        .ok_or(format!("mutants.yml publishes no {name}"))?;
    Ok(value.trim().parse()?)
}

/// One generated run: its mutants and each architecture's summaries, in plan order.
pub(crate) struct Run {
    /// The mutants' JSON, as cargo-mutants lists them.
    pub(crate) mutants: Vec<String>,
    /// x86_64's summary per mutant.
    pub(crate) x86: Vec<&'static str>,
    /// aarch64's summary per mutant.
    pub(crate) arm: Vec<&'static str>,
    /// Mutants per shard, as the plan job sizes it.
    pub(crate) per: usize,
}

/// The JSON cargo-mutants writes for mutant `index`.
pub(crate) fn mutant(index: usize) -> String {
    let line = index.saturating_add(10);
    let with = if index & 1 == 0 { "true" } else { "false" };
    format!(
        r#"{{"name":"src/m.rs:{line}:5: replace f -> bool with {with}","package":"larry-demo","file":"src/m.rs","function":{{"function_name":"f","return_type":"-> bool","span":{{"start":{{"line":1,"column":1}},"end":{{"line":99,"column":2}}}}}},"span":{{"start":{{"line":{line},"column":5}},"end":{{"line":{line},"column":9}}}},"replacement":"{with}","genre":"FnValue"}}"#
    )
}

/// One shard's outcomes file: the baseline, then each mutant it judged, then `extra`.
pub(crate) fn outcomes(
    run: &Run,
    side: &[&'static str],
    indices: &[usize],
    extra: Option<&str>,
) -> String {
    let mut entries = vec![r#"{"scenario":"Baseline","summary":"Success"}"#.to_owned()];
    for &index in indices {
        if let (Some(json), Some(drawn)) = (run.mutants.get(index), side.get(index)) {
            entries.push(format!(
                r#"{{"scenario":{{"Mutant":{json}}},"summary":"{drawn}","log_path":"log/m.log"}}"#
            ));
        }
    }
    entries.extend(extra.map(str::to_owned));
    format!(
        r#"{{"cargo_mutants_version":"27.1.0","outcomes":[{}],"total_mutants":{}}}"#,
        entries.join(","),
        indices.len()
    )
}

/// A run whose plan lists no mutant.
pub(crate) const fn no_mutants() -> Run {
    Run {
        mutants: Vec::new(),
        x86: Vec::new(),
        arm: Vec::new(),
        per: 2,
    }
}

/// A symbolic link at `at` naming `target`, on each platform's own call.
#[cfg(unix)]
pub(crate) fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

/// A symbolic link at `at` naming `target`, on each platform's own call.
#[cfg(windows)]
pub(crate) fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, at)
}

/// The valid job list: the plan, the warm skipped matrix entry, and every shard job ending
/// success on both architectures.
fn jobs(shards: usize) -> String {
    let mut entries = vec![
        r#"{"name":"plan","conclusion":"success"}"#.to_owned(),
        r#"{"name":"warm-aarch64","conclusion":"skipped"}"#.to_owned(),
    ];
    if shards == 0 {
        entries.push(
            r#"{"name":"shard ${{ matrix.arch }} ${{ matrix.k }}/${{ matrix.n }}","conclusion":"skipped"}"#
                .to_owned(),
        );
    }
    for arch in ["x86_64", "aarch64"] {
        for shard in 0..shards {
            entries.push(format!(
                r#"{{"name":"shard {arch} {shard}/{shards}","conclusion":"success"}}"#
            ));
        }
    }
    format!("[{}]", entries.join(","))
}

/// Writes a valid run's artifacts, job list and settings under `dir`, and returns the
/// settings file to judge against. A fault is a change made to this tree afterwards.
pub(crate) fn write_honest(dir: &Path, run: &Run, settings: &str) -> Check<PathBuf> {
    let artifacts = dir.join("artifacts");
    fs::create_dir_all(artifacts.join("mutants-plan"))?;
    let list = if run.mutants.is_empty() {
        String::new()
    } else {
        format!("[{}]", run.mutants.join(","))
    };
    fs::write(artifacts.join("mutants-plan/list.json"), list)?;
    fs::create_dir_all(artifacts.join("mutants-diff"))?;
    fs::write(
        artifacts.join("mutants-diff/pr.diff"),
        "diff --git a/src/m.rs b/src/m.rs\n",
    )?;
    let indices: Vec<usize> = (0..run.mutants.len()).collect();
    let chunks: Vec<&[usize]> = indices.chunks(run.per.max(1)).collect();
    for arch in ["x86_64", "aarch64"] {
        for (shard, chunk) in chunks.iter().enumerate() {
            let side = if arch == "x86_64" { &run.x86 } else { &run.arm };
            let folder = artifacts.join(format!("mutants-outcomes-{arch}-{shard}"));
            fs::create_dir_all(&folder)?;
            fs::write(
                folder.join("outcomes.json"),
                outcomes(run, side, chunk, None),
            )?;
        }
    }
    fs::write(dir.join("jobs.json"), jobs(chunks.len()))?;
    let path = dir.join("settings.yml");
    fs::write(&path, settings)?;
    Ok(path)
}

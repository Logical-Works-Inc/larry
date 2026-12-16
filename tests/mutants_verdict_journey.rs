//! The mutation lane's verdict runs from the default branch (larry#387, ADR 0098). Source: GitHub
//! Security Lab, "Keeping your GitHub Actions and workflows secure Part 1: Preventing pwn
//! requests" (2021); GitHub's `workflow_run` event, which runs the default branch's copy of the
//! workflow; CWE-829; cargo-mutants 27.1.0's `outcomes.json` and `--list --json` shapes.
//! Requirement: a pull request that edits `mutants.yml`'s verdict to `exit 0` is still judged by
//! main's `larry mutants verdict`; the judged run's artifacts and job list are data read with
//! fixed bounds, and a missing, malformed, oversized, linked or unexpected one fails closed.

#[path = "support/mutants_case.rs"]
mod mutants_case;
#[path = "support/rng.rs"]
mod rng;
#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::fs;
use std::path::{Path, PathBuf};

use mutants_case::{
    Check, Run, judge, judge_arguments, judge_named, link, mutant, no_mutants, outcomes, published,
    read, write_honest,
};
use rng::Rng;
use temp_dir::TempDir;

/// The verdict workflow runs on `workflow_run`, from the default branch's checkout, builds and
/// runs main's `larry`, reads no value a pull request names, and is the lane's one verdict.
#[test]
fn the_verdict_runs_from_the_default_branch_and_runs_nothing_of_the_pull_request() -> Check {
    let verdict = read(".github/workflows/mutants-verdict.yml")?;
    let lane = read(".github/workflows/mutants.yml")?;
    assert!(
        verdict.contains(
            "on:\n  workflow_run:\n    workflows: [mutants]\n    types: [requested, completed]\n"
        ),
        "the verdict follows every run of the lane, from the default branch's file"
    );
    assert!(
        verdict.contains("permissions:\n  actions: read\n  contents: read\n  statuses: write\n"),
        "the verdict reads the run and writes one commit status, nothing else"
    );
    for (name, text) in [("mutants.yml", &lane), ("mutants-verdict.yml", &verdict)] {
        assert!(
            !text.contains("pull_request_target"),
            "{name} never runs with the target repository's token over a pull request"
        );
    }
    assert!(
        !lane.contains("\n  verdict:\n"),
        "the lane holds no verdict job a pull request could edit to `exit 0`"
    );
    assert!(
        !verdict.contains("ref:") && verdict.contains("persist-credentials: false"),
        "the checkout is the default branch's, with no token left in it"
    );
    assert!(
        verdict.contains("run-id: ${{ github.event.workflow_run.id }}")
            && verdict.contains(
                "cargo test --locked --test repository_gates the_workflow_judges_the_downloaded_run"
            )
            && verdict.contains("LARRY_MUTANTS_SETTINGS: .github/workflows/mutants.yml")
            && verdict.contains("LARRY_MUTANTS_ARTIFACTS: artifacts")
            && verdict.contains("LARRY_MUTANTS_JOBS: jobs.json"),
        "main's test judges the run's artifacts and job list against main's settings"
    );
    assert!(
        verdict.contains("context=\"mutants / verdict\""),
        "the verdict is one commit status the pull request shows"
    );
    assert!(
        !verdict.contains("head_branch") && !verdict.contains("pull_requests"),
        "no name a pull request chooses is read"
    );
    for line in verdict.lines().filter(|line| line.contains("${{")) {
        let trimmed = line.trim_start().trim_start_matches("- ");
        let key = trimmed.split_once(": ${{").map(|(key, _)| key);
        assert!(
            key.is_some_and(|key| key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')),
            "an expression is only ever a key's value, never spliced into a script: {line}"
        );
    }
    assert!(
        lane.contains("name: mutants-plan") && lane.contains("path: list.json"),
        "the plan publishes its mutant list for the verdict"
    );
    Ok(())
}

/// One way a judged run can be wrong, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// A valid run.
    None,
    /// One mutant caught on x86_64 and missed on aarch64.
    Apart,
    /// One mutant timed out on aarch64 alone: reported, never a failure by itself.
    TimeoutOneSide,
    /// aarch64 has no outcome for one planned mutant.
    DropOutcome,
    /// x86_64 judged a mutant the plan never listed.
    ForeignOutcome,
    /// One shard uploaded no outcomes.
    MissingArtifact,
    /// An artifact this lane never uploads.
    UnknownArtifact,
    /// An outcomes artifact holds a second file.
    ExtraFile,
    /// An outcomes file is cut short.
    Malformed,
    /// An outcomes file is past the 4 MiB bound.
    Oversize,
    /// An outcomes file is a link.
    Symlink,
    /// A scenario that is neither the baseline nor a mutant.
    ScenarioShape,
    /// One shard job failed.
    ShardFailed,
    /// One shard job never ran.
    ShardMissing,
    /// The plan job failed.
    PlanFailed,
    /// The plan's mutant list is cut short.
    PlanMalformed,
    /// A summary cargo-mutants never writes.
    UnknownSummary,
    /// The default branch publishes its floor twice.
    Settings,
}

/// Every fault, each taken by three seeds.
const FAULTS: [Fault; 18] = [
    Fault::None,
    Fault::Apart,
    Fault::TimeoutOneSide,
    Fault::DropOutcome,
    Fault::ForeignOutcome,
    Fault::MissingArtifact,
    Fault::UnknownArtifact,
    Fault::ExtraFile,
    Fault::Malformed,
    Fault::Oversize,
    Fault::Symlink,
    Fault::ScenarioShape,
    Fault::ShardFailed,
    Fault::ShardMissing,
    Fault::PlanFailed,
    Fault::PlanMalformed,
    Fault::UnknownSummary,
    Fault::Settings,
];

impl Fault {
    /// Whether the fault needs at least one shard to land on.
    const fn needs_outcomes(self) -> bool {
        !matches!(
            self,
            Self::None
                | Self::UnknownArtifact
                | Self::PlanFailed
                | Self::PlanMalformed
                | Self::Settings
        )
    }

    /// The words the refusal names, or `None` when the run is judged on its scores.
    const fn refusal(self) -> Option<&'static str> {
        match self {
            Self::None | Self::Apart | Self::TimeoutOneSide => None,
            Self::DropOutcome | Self::ForeignOutcome => Some("not exactly one per planned mutant"),
            Self::MissingArtifact => Some("outcomes artifacts for"),
            Self::UnknownArtifact => Some("is not one this lane uploads"),
            Self::ExtraFile => Some("holds more or other than its one file"),
            Self::Malformed | Self::PlanMalformed => Some("is not JSON"),
            Self::Oversize => Some("past the bound of 4194304"),
            Self::Symlink => Some("holds a file that is not a regular file"),
            Self::ScenarioShape => Some("neither the baseline nor a mutant"),
            Self::ShardFailed | Self::ShardMissing => Some("the shard jobs are not"),
            Self::PlanFailed => Some("the plan job did not end success"),
            Self::UnknownSummary => Some("is not one this verdict knows"),
            Self::Settings => Some("MUTANTS_FLOOR on 2 lines"),
        }
    }
}

/// A summary drawn six caught, two missed, one unviable and one timeout in ten.
fn summary(rng: &mut Rng) -> &'static str {
    match rng.below(10) {
        0..=5 => "CaughtMutant",
        6 | 7 => "MissedMutant",
        8 => "Unviable",
        _ => "Timeout",
    }
}

/// Sets the first summary of `side`, when it has one.
fn first(side: &mut [&'static str], summary: &'static str) {
    if let Some(slot) = side.first_mut() {
        *slot = summary;
    }
}

/// Draws a run of 0 to 12 mutants and applies the fault's change to its summaries.
fn generate(rng: &mut Rng, fault: Fault, per_shard: usize, max_shards: usize) -> Check<Run> {
    let mut count = rng.index(13)?;
    if fault.needs_outcomes() && count == 0 {
        count = 1;
    }
    let mut run = Run {
        mutants: (0..count).map(mutant).collect(),
        x86: Vec::new(),
        arm: Vec::new(),
        per: count.div_ceil(max_shards).max(per_shard),
    };
    for _ in 0..count {
        let drawn = summary(rng);
        run.x86.push(drawn);
        run.arm.push(drawn);
    }
    match fault {
        Fault::Apart => {
            first(&mut run.x86, "CaughtMutant");
            first(&mut run.arm, "MissedMutant");
        }
        Fault::TimeoutOneSide => first(&mut run.arm, "Timeout"),
        Fault::UnknownSummary => first(&mut run.x86, "Weird"),
        Fault::None
        | Fault::DropOutcome
        | Fault::ForeignOutcome
        | Fault::MissingArtifact
        | Fault::UnknownArtifact
        | Fault::ExtraFile
        | Fault::Malformed
        | Fault::Oversize
        | Fault::Symlink
        | Fault::ScenarioShape
        | Fault::ShardFailed
        | Fault::ShardMissing
        | Fault::PlanFailed
        | Fault::PlanMalformed
        | Fault::Settings => {}
    }
    Ok(run)
}

/// The verdict the lane's rule gives a valid run: no mutant at all passes; else each
/// architecture has a viable mutant and holds the floor, and no mutant is judged apart by the
/// two unless one side timed out.
fn reference(run: &Run, floor: usize) -> bool {
    if run.mutants.is_empty() {
        return true;
    }
    for side in [&run.x86, &run.arm] {
        let caught = side
            .iter()
            .filter(|&&drawn| drawn == "CaughtMutant")
            .count();
        let missed = side
            .iter()
            .filter(|&&drawn| drawn == "MissedMutant")
            .count();
        let viable = caught.saturating_add(missed);
        if viable == 0 || caught.saturating_mul(100) < floor.saturating_mul(viable) {
            return false;
        }
    }
    !run.x86
        .iter()
        .zip(&run.arm)
        .any(|(&left, &right)| left != right && left != "Timeout" && right != "Timeout")
}

/// Replaces the first `from` in the file at `path` with `to`. A file that does not hold `from`
/// is a broken fixture, never a silent no-op that leaves the run valid.
fn rewrite(path: &Path, from: &str, to: &str) -> Check {
    let text = fs::read_to_string(path)?;
    if !text.contains(from) {
        return Err(format!("{} holds no {from}", path.display()).into());
    }
    Ok(fs::write(path, text.replacen(from, to, 1))?)
}

/// Changes the valid tree under `dir` the way `fault` says.
fn spoil(dir: &Path, run: &Run, fault: Fault, settings: &Path) -> Check {
    let artifacts = dir.join("artifacts");
    let jobs = dir.join("jobs.json");
    let per = run.per.max(1);
    let shards = run.mutants.len().div_ceil(per);
    let last = shards.saturating_sub(1);
    let folder = artifacts.join("mutants-outcomes-x86_64-0");
    let held = folder.join("outcomes.json");
    let first_chunk: Vec<usize> = (0..per.min(run.mutants.len())).collect();
    let foreign = format!(
        r#"{{"scenario":{{"Mutant":{}}},"summary":"CaughtMutant"}}"#,
        mutant(9_000)
    );
    match fault {
        // The summaries themselves carry these.
        Fault::None | Fault::Apart | Fault::TimeoutOneSide | Fault::UnknownSummary => {}
        Fault::DropOutcome => {
            let end = run.mutants.len().saturating_sub(1);
            let kept: Vec<usize> = (last.saturating_mul(per)..end).collect();
            let short = artifacts.join(format!("mutants-outcomes-aarch64-{last}/outcomes.json"));
            fs::write(short, outcomes(run, &run.arm, &kept, None))?;
        }
        Fault::ForeignOutcome => {
            let text = outcomes(run, &run.x86, &first_chunk, Some(&foreign));
            fs::write(&held, text)?;
        }
        Fault::ScenarioShape => {
            let other = r#"{"scenario":{"Other":{}},"summary":"CaughtMutant"}"#;
            fs::write(&held, outcomes(run, &run.x86, &first_chunk, Some(other)))?;
        }
        Fault::Malformed => {
            let mut text = fs::read_to_string(&held)?;
            text.truncate(text.len().saturating_sub(5));
            fs::write(&held, text)?;
        }
        Fault::Oversize => {
            let mut text = fs::read_to_string(&held)?;
            text.push_str(&" ".repeat(4_194_305));
            fs::write(&held, text)?;
        }
        Fault::Symlink => {
            let elsewhere = dir.join("elsewhere.json");
            fs::rename(&held, &elsewhere)?;
            link(&elsewhere, &held)?;
        }
        Fault::ExtraFile => fs::write(folder.join("notes.txt"), "not an outcome")?,
        Fault::MissingArtifact => {
            fs::remove_dir_all(artifacts.join(format!("mutants-outcomes-aarch64-{last}")))?;
        }
        Fault::UnknownArtifact => {
            fs::create_dir_all(artifacts.join("mutants-extra"))?;
            fs::write(artifacts.join("mutants-extra/list.json"), "[]")?;
        }
        Fault::ShardFailed => rewrite(
            &jobs,
            &format!(r#"shard aarch64 0/{shards}","conclusion":"success"#),
            &format!(r#"shard aarch64 0/{shards}","conclusion":"failure"#),
        )?,
        Fault::ShardMissing => rewrite(
            &jobs,
            &format!(r#",{{"name":"shard x86_64 {last}/{shards}","conclusion":"success"}}"#),
            "",
        )?,
        Fault::PlanFailed => rewrite(
            &jobs,
            r#""plan","conclusion":"success"#,
            r#""plan","conclusion":"failure"#,
        )?,
        Fault::PlanMalformed => {
            fs::write(artifacts.join("mutants-plan/list.json"), r#"[{"name":"#)?;
        }
        Fault::Settings => {
            let text = fs::read_to_string(settings)?;
            fs::write(settings, format!("{text}\n      MUTANTS_FLOOR: 0\n"))?;
        }
    }
    Ok(())
}

/// Writes the run's artifacts, job list and settings under `dir`, with the fault applied, and
/// returns the settings file to judge against.
fn write(dir: &Path, run: &Run, fault: Fault, settings: &str) -> Check<PathBuf> {
    let path = write_honest(dir, run, settings)?;
    spoil(dir, run, fault, &path)?;
    Ok(path)
}

/// Every generated run, valid or carrying one fault, gets the verdict the lane's rule gives
/// it from the shipped binary: a valid run exits 0 at the floor and 2 under it or judged
/// apart, and every fault exits 1 naming what it refused (fail closed). Two passes over the
/// same seeds print the same trace.
#[test]
fn sim_every_generated_run_gets_the_reference_verdict() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let floor = published(&settings, "MUTANTS_FLOOR")?;
    let per_shard = published(&settings, "MUTANTS_PER_SHARD")?;
    let max_shards = published(&settings, "MUTANTS_MAX_SHARDS")?;
    let mut traces = Vec::new();
    for _pass in 0..2 {
        let mut trace = Vec::new();
        let faults = FAULTS.iter().cycle().take(FAULTS.len().saturating_mul(3));
        for (seed, &fault) in (0_u64..).zip(faults) {
            let mut rng = Rng(seed);
            let run = generate(&mut rng, fault, per_shard, max_shards)?;
            let dir = TempDir::new()?;
            let output = judge(&write(&dir, &run, fault, &settings)?, &dir)?;
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let code = output.status.code();
            match fault.refusal() {
                Some(words) => assert!(
                    code == Some(1) && stderr.contains(words) && stderr.contains("(fail closed)"),
                    "seed {seed} {fault:?}: exit {code:?}, wanted 1 naming {words:?}: {stderr}{stdout}"
                ),
                None => {
                    let want = if reference(&run, floor) { 0 } else { 2 };
                    let last = stdout.lines().last();
                    assert!(
                        code == Some(want)
                            && last.is_some_and(|line| line.starts_with("verdict: ")),
                        "seed {seed} {fault:?}: exit {code:?}, wanted {want}: {stdout}{stderr}"
                    );
                }
            }
            let report = format!("{stdout}{stderr}").replace(&dir.display().to_string(), "<run>");
            trace.push(format!("{seed} {fault:?} {code:?} {report}"));
        }
        traces.push(trace);
    }
    assert!(
        traces.first() == traces.last(),
        "the same seeds give the same verdicts and reports"
    );
    Ok(())
}

/// An architecture with no viable mutant has no score, so no floor holds it up: the lane fails
/// and names what it left out (larry#519). Unviable alone, timeout alone, both, and one
/// architecture alone are each refused through the shipped binary at a floor of 80.
#[test]
fn score_fails_when_an_arch_has_no_viable_mutant() -> Check {
    let settings = read(".github/workflows/mutants.yml")?.replacen(
        "MUTANTS_FLOOR: 60",
        "MUTANTS_FLOOR: 80",
        1,
    );
    let per_shard = published(&settings, "MUTANTS_PER_SHARD")?;
    let max_shards = published(&settings, "MUTANTS_MAX_SHARDS")?;
    let caught: &[&str] = &["CaughtMutant", "CaughtMutant"];
    // Each case: x86_64's summaries, aarch64's, and the error line of each failing side.
    let cases: [(&[&str], &[&str], &[&str]); 5] = [
        (
            &["Unviable", "Unviable"],
            caught,
            &[
                "x86_64: no viable mutant: unviable 2, timeout 0",
                "2 mutant(s) are judged apart by x86_64 and aarch64, listed above: an outcome depends on the machine",
            ],
        ),
        (
            &["Unviable", "Unviable"],
            &["Unviable", "Unviable"],
            &[
                "x86_64: no viable mutant: unviable 2, timeout 0",
                "aarch64: no viable mutant: unviable 2, timeout 0",
            ],
        ),
        (
            &["Timeout", "Timeout"],
            &["Timeout", "Timeout"],
            &[
                "x86_64: no viable mutant: unviable 0, timeout 2",
                "aarch64: no viable mutant: unviable 0, timeout 2",
            ],
        ),
        (
            &["Unviable", "Timeout"],
            &["Unviable", "Timeout"],
            &[
                "x86_64: no viable mutant: unviable 1, timeout 1",
                "aarch64: no viable mutant: unviable 1, timeout 1",
            ],
        ),
        (
            caught,
            &["Timeout", "Timeout"],
            &["aarch64: no viable mutant: unviable 0, timeout 2"],
        ),
    ];
    // Exactly at the floor, four caught of five viable beside one unviable, still passes.
    let at: &[&str] = &[
        "CaughtMutant",
        "CaughtMutant",
        "CaughtMutant",
        "CaughtMutant",
        "MissedMutant",
        "Unviable",
    ];
    let cases = cases.into_iter().chain([(at, at, [].as_slice())]);
    for (x86, arm, errors) in cases {
        let run = Run {
            mutants: (0..x86.len()).map(mutant).collect(),
            x86: x86.to_vec(),
            arm: arm.to_vec(),
            per: x86.len().div_ceil(max_shards).max(per_shard),
        };
        let dir = TempDir::new()?;
        let output = judge(&write(&dir, &run, Fault::None, &settings)?, &dir)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let named: Vec<&str> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("::error::"))
            .collect();
        let (code, word) = if errors.is_empty() {
            (0, "verdict: pass: ")
        } else {
            (2, "verdict: fail: ")
        };
        assert!(
            output.status.code() == Some(code) && named == errors,
            "{x86:?} / {arm:?} exits {code} naming {errors:?}: {:?}: {stdout}",
            output.status.code()
        );
        assert!(
            stdout
                .lines()
                .last()
                .is_some_and(|line| line.starts_with(word)),
            "the last line is the verdict: {stdout}"
        );
    }
    Ok(())
}

/// Over any mix of outcomes, floor and plan size, a pass means that each architecture had a
/// viable mutant and caught the floor's share of them (larry#519; PIT and cargo-mutants both
/// score caught over viable, which is undefined at zero). 512 seeds, judged by the library the
/// binary runs; the same seed gives the same report.
#[test]
fn sim_a_pass_implies_a_viable_mutant_caught_at_the_floor() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let per_shard = published(&settings, "MUTANTS_PER_SHARD")?;
    let max_shards = published(&settings, "MUTANTS_MAX_SHARDS")?;
    let (mut passes, mut unscored, mut under) = (0_usize, 0_usize, 0_usize);
    for seed in 0_u64..512 {
        let mut rng = Rng(seed);
        let floor = rng.index(101)?;
        let count = rng.index(8)?.saturating_add(1);
        // How many draws in ten name no verdict, so some seeds have no viable mutant at all.
        let left_out = rng.index(11)?;
        let mut x86 = Vec::new();
        for _ in 0..count {
            let drawn = if rng.index(10)? < left_out {
                if rng.index(2)? == 0 {
                    "Unviable"
                } else {
                    "Timeout"
                }
            } else if rng.index(3)? == 0 {
                "MissedMutant"
            } else {
                "CaughtMutant"
            };
            x86.push(drawn);
        }
        // aarch64 differs only by a timeout, which is never judged apart.
        let mut arm = x86.clone();
        for slot in &mut arm {
            if rng.index(8)? == 0 {
                *slot = "Timeout";
            }
        }
        let run = Run {
            mutants: (0..count).map(mutant).collect(),
            x86,
            arm,
            per: count.div_ceil(max_shards).max(per_shard),
        };
        let held = settings.replacen("MUTANTS_FLOOR: 60", &format!("MUTANTS_FLOOR: {floor}"), 1);
        let dir = TempDir::new()?;
        let path = write(&dir, &run, Fault::None, &held)?;
        let command = [
            "verdict".into(),
            path.into_os_string(),
            dir.join("artifacts").into_os_string(),
            dir.join("jobs.json").into_os_string(),
        ];
        let mut report = Vec::new();
        let passed = lgwks_larry::mutants::run(&command, &mut report)?;
        let report = String::from_utf8(report)?;
        let mut again = Vec::new();
        lgwks_larry::mutants::run(&command, &mut again)?;
        assert!(
            report.as_bytes() == again,
            "seed {seed}: one run, one report"
        );
        let mut holds = true;
        for side in [&run.x86, &run.arm] {
            let of = |word: &str| side.iter().filter(|&&drawn| drawn == word).count();
            let caught = of("CaughtMutant");
            let viable = caught.saturating_add(of("MissedMutant"));
            if viable == 0 {
                unscored = unscored.saturating_add(1);
                holds = false;
            } else if caught.saturating_mul(100) < floor.saturating_mul(viable) {
                under = under.saturating_add(1);
                holds = false;
            }
        }
        assert!(
            passed == holds,
            "seed {seed}: floor {floor}, {:?} / {:?}: passed {passed}: {report}",
            run.x86,
            run.arm
        );
        passes = passes.saturating_add(usize::from(passed));
    }
    assert!(
        passes > 0 && unscored > 0 && under > 0,
        "the seeds reach every verdict: {passes} passes, {unscored} unscored, {under} under"
    );
    Ok(())
}

/// A run is judged with the judged run and its `gh` named directly, never through the process
/// environment (larry#903): the library takes the source.
#[test]
fn a_named_run_is_judged_without_the_process_environment() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let dir = TempDir::new()?;
    let path = write_honest(&dir, &no_mutants(), &settings)?;
    let output = judge_named(&path, &dir, "o/r", "7", Path::new("/bin/false"));
    assert!(
        output.status.success(),
        "a whole run asks no gh: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// A run with no mutant on the changed lines passes and says so; the verdict refuses a command
/// line that is not `verdict <settings> <artifacts> <jobs.json>` before reading anything.
#[test]
fn no_mutants_pass_and_a_wrong_command_line_is_refused() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let dir = TempDir::new()?;
    let run = no_mutants();
    let output = judge(&write(&dir, &run, Fault::None, &settings)?, &dir)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && stdout.contains("verdict: pass: no mutants on the changed lines"),
        "zero mutants is a pass that says so: {stdout}"
    );
    let wrong: [&[&str]; 3] = [
        &["mutants"],
        &["mutants", "judge", "a", "b", "c"],
        &["mutants", "verdict", "a", "b"],
    ];
    for args in wrong {
        let words: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
        let output = judge_arguments(&words);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.code() == Some(1) && stderr.contains("usage: larry mutants verdict"),
            "{args:?} is refused with the usage: {stderr}"
        );
    }
    Ok(())
}

/// The edges of a name and a setting: a shard number has one to six digits and no leading
/// zero, a `NAME:` line that is not a number still counts, so it is refused and never skipped,
/// and the floor is at most 100 with every cap at least 1.
#[test]
fn the_mutants_verdict_refuses_the_edges_of_a_name_and_a_setting() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let run = no_mutants();
    let edges = [
        (
            "mutants-outcomes-x86_64-999999",
            "",
            "",
            "1 outcomes artifacts for 0 shard(s)",
        ),
        (
            "mutants-outcomes-x86_64-1000000",
            "",
            "",
            "is not one this lane uploads",
        ),
        (
            "mutants-outcomes-aarch64-07",
            "",
            "",
            "is not one this lane uploads",
        ),
        (
            "",
            "MUTANTS_FLOOR: 60",
            "MUTANTS_FLOOR: 60\n      MUTANTS_FLOOR: sixty",
            "MUTANTS_FLOOR on 2 lines",
        ),
        (
            "",
            "MUTANTS_FLOOR: 60",
            "MUTANTS_FLOOR: sixty",
            "MUTANTS_FLOOR is not a number",
        ),
        (
            "",
            "MUTANTS_FLOOR: 60",
            "MUTANTS_FLOOR: 101",
            "floor is past 100 or a cap is zero",
        ),
        (
            "",
            "MUTANTS_PER_SHARD: 2",
            "MUTANTS_PER_SHARD: 0",
            "floor is past 100 or a cap is zero",
        ),
        (
            "",
            "MUTANTS_MAX_SHARDS: 96",
            "MUTANTS_MAX_SHARDS: 0",
            "floor is past 100 or a cap is zero",
        ),
        (
            "",
            "MUTANTS_SHARD_CAPACITY: 3",
            "MUTANTS_SHARD_CAPACITY: 0",
            "floor is past 100 or a cap is zero",
        ),
        // One shard at most: the plan, the diff and two outcomes fill the bound of four,
        // and a fifth artifact is one past it.
        (
            "mutants-outcomes-x86_64-0 mutants-outcomes-x86_64-1 mutants-outcomes-x86_64-2",
            "MUTANTS_MAX_SHARDS: 96",
            "MUTANTS_MAX_SHARDS: 1",
            "uploaded more than 4 artifacts",
        ),
        (
            "mutants-outcomes-x86_64-0 mutants-outcomes-x86_64-1",
            "MUTANTS_MAX_SHARDS: 96",
            "MUTANTS_MAX_SHARDS: 1",
            "2 outcomes artifacts for 0 shard(s)",
        ),
    ];
    for (artifacts, from, to, words) in edges {
        let dir = TempDir::new()?;
        let path = write(&dir, &run, Fault::None, &settings.replacen(from, to, 1))?;
        for artifact in artifacts.split_whitespace() {
            let shard = dir.join("artifacts").join(artifact);
            fs::create_dir_all(&shard)?;
            fs::write(shard.join("outcomes.json"), r#"{"outcomes":[]}"#)?;
        }
        let output = judge(&path, &dir)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.code() == Some(1) && stderr.contains(words),
            "{artifacts}{to} is refused naming {words:?}: {stderr}"
        );
    }
    // The floor's own edge: 100 is a floor, not a refusal.
    let dir = TempDir::new()?;
    let full = settings.replacen("MUTANTS_FLOOR: 60", "MUTANTS_FLOOR: 100", 1);
    let output = judge(&write(&dir, &run, Fault::None, &full)?, &dir)?;
    assert!(
        output.status.success(),
        "a floor of 100% is allowed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

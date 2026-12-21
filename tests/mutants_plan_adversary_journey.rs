//! The mutation lane's plan and shard steps, run as the runner runs them from `mutants.yml`
//! (larry#944, ADR 0066): one machine an architecture judges a sample of at most 6 mutants
//! spread over the changed lines, the shard judges the mutants the plan listed, a tool that fails
//! is never a plan of no mutants, and the plan, the matrix and the verdict agree on the machines.
//!
//! Source: a head commit is chosen by its author, and a run is drawn again by a reopen, so the pull request picks the sample (CWE-807), a failed tool
//! must fail the lane closed (ADR 0098), and a machine's limit must hold for the work it is given
//! (CWE-400). The stand-in `cargo` and `git` live in `tests/support/plan_lane.rs`.

#[path = "support/plan_lane.rs"]
mod plan_lane;
#[path = "support/temp_dir.rs"]
mod temp_dir;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use plan_lane::{
    Check, Draw, Lane, Tree, assert_spread, job, legs_of, lines_of, mutant_json, mutant_name,
    number, planned, pull_of, referenced, template,
};
use temp_dir::TempDir;

/// The pull request that made this change.
const PULL: &str = "1049";

/// A red pull request is not drawn again until it passes. Story: its author reopens it and pushes
/// empty commits, each a new run at a new head; every run must judge the one evenly spread class
/// of at most 6 mutants the pull request had, and name it in the outputs the shard job reads.
#[test]
fn sim_a_pull_request_judges_one_spread_class_of_at_most_six_on_every_run() -> Check {
    let lane = Lane::read()?;
    let mut draw = Draw(0x0944);
    let bounds = [1_usize, 2, 5, 6, 7, 12, 13, 36, 37, 38];
    for round in 0..40 {
        let count = match bounds.get(round) {
            Some(&bound) => bound,
            None => draw.below(400).saturating_add(1),
        };
        let pull = pull_of(&mut draw);
        let (tree, ran) = planned(&lane, count, &pull)?;
        let kept = tree.listed()?;
        assert_spread(&kept, count, &pull);
        let of = count.div_ceil(6).max(1);
        let first = kept.first().copied().ok_or("the sample is empty")?;
        assert_eq!(
            tree.outputs()?,
            vec![
                format!("count={}", kept.len()),
                "shards=1".to_owned(),
                format!("sample={first}/{of}"),
            ],
            "{count} at {pull}: the outputs name the class the list holds"
        );
        for retry in ["1", "2"] {
            let redrawn = [
                ("RUN_ID", retry),
                ("GITHUB_RUN_ID", retry),
                ("HEAD_SHA", retry),
                ("GITHUB_SHA", retry),
            ];
            let again = tree.plan_with(&lane, Some(&pull), "main", &redrawn)?;
            assert_eq!(
                again.stdout, ran.stdout,
                "{retry}: one pull request, one log"
            );
            assert_eq!(
                tree.listed()?,
                kept,
                "{retry}: a retry judges the same mutants"
            );
        }
        let lines = tree.outputs()?;
        assert_eq!(
            lines.len(),
            9,
            "{pull}: three plans wrote three outputs each: {lines:?}"
        );
        let distinct: BTreeSet<&String> = lines.iter().collect();
        assert_eq!(
            distinct.len(),
            3,
            "{pull}: a retry wrote another value: {lines:?}"
        );
    }
    Ok(())
}

/// Every class is drawn. Story: 120 pull requests of 33 mutants (6 classes): across their numbers every class is drawn often and together they judge every
/// mutant, so no place in a diff is one the lane never looks at.
#[test]
fn sim_many_pull_requests_judge_every_place_and_starve_no_class() -> Check {
    let lane = Lane::read()?;
    let mut draw = Draw(0x1944);
    let count = 33_usize;
    let mut drawn = vec![0_usize; count.div_ceil(6)];
    let mut judged = BTreeSet::new();
    for _ in 0..120 {
        let pull = pull_of(&mut draw);
        let kept = planned(&lane, count, &pull)?.0.listed()?;
        assert_spread(&kept, count, &pull);
        if let Some(slot) = kept.first().and_then(|&first| drawn.get_mut(first)) {
            *slot = slot.saturating_add(1);
        }
        judged.extend(kept);
    }
    assert_eq!(
        judged,
        (0..count).collect::<BTreeSet<usize>>(),
        "the pull requests judge every mutant, tally {drawn:?}"
    );
    assert!(
        drawn.iter().all(|&times| times >= 8),
        "a class is starved of its turn: {drawn:?}"
    );
    Ok(())
}

/// A pull request grows. Story: a rename of a whole tree plans 100, 1,000, 10,000 then 100,000
/// mutants and the lane must still ask one machine an architecture for at most 6 of them, spread
/// from the first changed line to the last, however large the list, and say so in its log.
#[test]
fn sim_a_hundred_thousand_mutants_never_add_a_machine() -> Check {
    let lane = Lane::read()?;
    let mut draw = Draw(0x2944);
    for count in [100_usize, 1_000, 10_000, 100_000] {
        let pull = pull_of(&mut draw);
        let (tree, ran) = planned(&lane, count, &pull)?;
        let kept = tree.listed()?;
        assert_spread(&kept, count, &pull);
        assert_eq!(tree.output("shards")?, "1", "{count} mutants are one shard");
        let said = format!(
            "mutants on the changed lines: {count}, judged: {}",
            kept.len()
        );
        assert!(
            ran.stdout.contains(&said),
            "the log tells how many of {count} were judged: {}",
            ran.stdout
        );
    }
    Ok(())
}

/// A tool that crashes is not a plan of nothing. Story: cargo-mutants dies on the first listing,
/// is killed by the OOM reaper on the sampled one, prints half of its JSON, or prints an error
/// and exits 0, or `git` has no `origin/main`: the plan step must fail with no `count`,
/// `shards` or `sample` written, never `shards=0`, which the verdict reads as a pull request
/// with nothing to judge.
#[test]
fn a_listing_that_fails_never_becomes_a_plan_of_no_mutants() -> Check {
    let lane = Lane::read()?;
    let half = ("partial", "[{\"name\":\"src/m.rs:1");
    let cases: [(&str, &[(&str, &str)]); 8] = [
        ("first listing exits 101", &[("fail_at", "1:101")]),
        ("sampled listing exits 101", &[("fail_at", "2:101")]),
        ("first listing dies half way", &[("fail_at", "1:101"), half]),
        (
            "sampled listing is killed half way",
            &[("fail_at", "2:137"), half],
        ),
        (
            "first listing prints an error, exits 0",
            &[("garbage_at", "1")],
        ),
        (
            "sampled listing prints an error, exits 0",
            &[("garbage_at", "2")],
        ),
        ("git has no origin ref", &[("git_rc", "128")]),
        ("first listing exits 1", &[("fail_at", "1:1")]),
    ];
    for (story, files) in cases {
        let tree = Tree::new(20, "earlier=1\n")?;
        for &(name, body) in files {
            tree.put(name, body)?;
        }
        let ran = tree.plan(&lane, Some(PULL), "main")?;
        assert!(
            ran.code.is_some_and(|code| code != 0),
            "{story}: the plan step passed with {:?}",
            ran.stdout
        );
        assert_eq!(
            tree.outputs()?,
            vec!["earlier=1".to_owned()],
            "{story}: no output names a plan"
        );
        assert!(
            !ran.stdout.contains("judged:"),
            "{story}: the log claims a judgement: {}",
            ran.stdout
        );
    }
    Ok(())
}

/// The pull request number reaches the script as text. Story: one that is missing, empty, no number, or
/// shaped like a command (`$(...)`, a backtick, `a[$(...)]`, `;`) must stop the plan with
/// nothing written and run nothing, so nothing but a number chooses a class.
#[test]
fn sim_a_pull_request_that_is_no_number_picks_no_sample_and_runs_nothing() -> Check {
    let lane = Lane::read()?;
    let pulls: [Option<&str>; 11] = [
        None,
        Some(""),
        Some("zz"),
        Some("g1234567"),
        Some("-1"),
        Some("0x1f"),
        Some("a[$(touch PWNED)]"),
        Some("$(touch PWNED)0"),
        Some("`touch PWNED`aa"),
        Some("1;touch PWNED"),
        Some("1 +touch"),
    ];
    for pull in pulls {
        let tree = Tree::new(30, "earlier=1\n")?;
        let ran = tree.plan(&lane, pull, "main")?;
        assert!(
            ran.code.is_some_and(|code| code != 0),
            "{pull:?}: the plan step passed: {}",
            ran.stdout
        );
        assert_eq!(
            tree.outputs()?,
            vec!["earlier=1".to_owned()],
            "{pull:?}: the plan wrote an output"
        );
        for place in ["PWNED", "work/PWNED"] {
            assert!(
                !tree.dir.join(place).exists(),
                "{pull:?}: a command ran and made {place}"
            );
        }
    }
    Ok(())
}

/// The shard job gets the plan's sample through one output. Story: the plan and the shard are two
/// jobs on two machines; whatever the pull request's size or number, the mutants the shard runs
/// are exactly the mutants the plan listed for the verdict to hold it to, in order.
#[test]
fn sim_the_shard_judges_exactly_the_mutants_the_plan_listed() -> Check {
    let lane = Lane::read()?;
    let mut draw = Draw(0x3944);
    for _ in 0..16 {
        let count = draw.below(300).saturating_add(1);
        let pull = pull_of(&mut draw);
        let tree = planned(&lane, count, &pull)?.0;
        let listed: Vec<String> = tree.listed()?.into_iter().map(mutant_name).collect();
        let sample = tree.output("sample")?;
        let shard = tree.shard(&lane)?;
        assert_eq!(
            shard.code,
            Some(0),
            "{sample}: {} {}",
            shard.stdout,
            shard.stderr
        );
        assert_eq!(
            tree.get("ran")?,
            lines_of(&listed),
            "{count} mutants at {pull}, sample {sample}: the shard ran other mutants than listed"
        );
        let call = tree.last_call()?;
        for flag in [
            "--workspace",
            "--in-diff pr.diff",
            "--in-place",
            "--baseline skip",
            "--test-tool nextest",
            "--cargo-arg=--locked",
        ] {
            assert!(
                call.contains(flag),
                "the shard's cargo call lacks {flag}: {call}"
            );
        }
        assert_eq!(
            tree.get("incremental")?.lines().last(),
            Some("1"),
            "the shard builds incrementally though the cache sets it off"
        );
    }
    Ok(())
}

/// The outputs are the plan's only way to reach the shard. Story: the runner's output file
/// is a directory, gone, or on a disk that cannot take the write; a plan that cannot say what it
/// sampled must fail, never pass and leave the shard job an empty sample.
#[test]
fn a_plan_that_cannot_write_its_outputs_fails() -> Check {
    let lane = Lane::read()?;
    let tree = Tree::new(20, "")?;
    let folder = tree.dir.join("outputs-folder");
    fs::create_dir(&folder)?;
    let target = folder.to_string_lossy().into_owned();
    let ran = tree.plan_with(
        &lane,
        Some(PULL),
        "main",
        &[("GITHUB_OUTPUT", target.as_str())],
    )?;
    assert!(
        ran.code.is_some_and(|code| code != 0),
        "the plan passed with nowhere to write: {}",
        ran.stdout
    );
    let gone = tree.dir.join("no-such-folder").join("outputs");
    let target = gone.to_string_lossy().into_owned();
    let ran = tree.plan_with(
        &lane,
        Some(PULL),
        "main",
        &[("GITHUB_OUTPUT", target.as_str())],
    )?;
    assert!(
        ran.code.is_some_and(|code| code != 0),
        "the plan passed with a missing output folder: {}",
        ran.stdout
    );
    assert!(
        !gone.exists(),
        "the plan made the folder it could not write to"
    );
    Ok(())
}

/// Only three exit codes of cargo-mutants are outcomes. Story: the runner is out of disk, the
/// tool hits a usage error, the kernel kills it, or the plan's output never arrived: each exit
/// code from 0 to 255 ends the shard step with that same code unless it is 0, 2 or 3 (caught,
/// missed, timeout), a killed cargo fails it, and a missing sample stops before cargo runs.
#[test]
fn sim_a_shard_ends_in_an_outcome_only_on_exit_0_2_or_3() -> Check {
    let lane = Lane::read()?;
    let tree = Tree::new(3, "")?;
    tree.put_work("pr.diff", "diff --git a/src/m.rs b/src/m.rs\n")?;
    for code in 0_i32..=255 {
        tree.put("exit_code", &code.to_string())?;
        let ran = tree.shard_with(&lane, Some("0/1"), true)?;
        if matches!(code, 0 | 2 | 3) {
            assert_eq!(
                ran.code,
                Some(0),
                "exit {code} is an outcome: {}",
                ran.stdout
            );
            assert!(
                !ran.stdout.contains("::error::"),
                "exit {code} is an outcome: {}",
                ran.stdout
            );
        } else {
            assert_eq!(
                ran.code,
                Some(code),
                "exit {code} judged nothing: {}",
                ran.stdout
            );
            assert!(
                ran.stdout.contains("::error::") && ran.stdout.contains("0/1"),
                "exit {code} must name its sample in an error: {}",
                ran.stdout
            );
        }
    }
    tree.put("die", "kill")?;
    let killed = tree.shard_with(&lane, Some("0/1"), true)?;
    assert_eq!(
        killed.code,
        Some(137),
        "a killed cargo judged nothing: {}",
        killed.stdout
    );
    let fresh = Tree::new(3, "")?;
    fresh.put_work("pr.diff", "diff\n")?;
    let missing = fresh.shard_with(&lane, None, false)?;
    assert!(
        missing.code.is_some_and(|code| code != 0),
        "a shard with no sample passed: {}",
        missing.stdout
    );
    assert!(
        fresh.get("cargo_calls").is_err() && fresh.get("ran").is_err(),
        "cargo ran without a sample"
    );
    Ok(())
}

/// A hanging mutant costs its whole timeout. Story: a sample of 6 holds `replace wait with ()` in
/// loops that poll, and every one of them hangs; each ends at `--timeout`, which the verdict
/// counts as an outcome and leaves out of its denominator, so the machine's own limit must
/// outlast capacity times that timeout or the job is cut and the verdict fails closed.
#[test]
fn a_shard_whose_mutants_all_hang_ends_before_its_machine_is_cut() -> Check {
    let text = Lane::read()?.text;
    let shard = job(&text, "shard")?;
    let minutes = shard
        .lines()
        .find_map(|line| line.strip_prefix("    timeout-minutes: "))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or("the shard job has no timeout-minutes")?;
    let each = shard
        .split("--timeout ")
        .skip(1)
        .filter_map(|rest| rest.split_whitespace().next())
        .find_map(|value| value.parse::<usize>().ok())
        .ok_or("the shard has no --timeout")?;
    let capacity = number(&text, "MUTANTS_SHARD_CAPACITY")?;
    // Runs 50867255685 and 50870529070: the slowest first build and the slowest later one.
    let builds = 172_usize
        .saturating_mul(capacity.saturating_sub(1))
        .saturating_add(476);
    let worst = capacity.saturating_mul(each).saturating_add(builds);
    assert!(
        minutes.saturating_mul(60) >= worst,
        "{capacity} mutants of {each} s each take {worst} s with their builds when all hang, past the {minutes} minutes the machine has"
    );
    Ok(())
}

/// Writes the artifacts and job list GitHub holds after the lane ran `kept` on each leg of
/// `block`'s matrix, every mutant caught, and returns the settings path to judge against.
fn write_run(dir: &Path, text: &str, kept: &[usize], shards: usize, block: &str) -> Check<PathBuf> {
    let job_name = template(block, "shard ")?;
    let artifact_name = template(block, "mutants-outcomes-")?;
    let json: Vec<String> = kept.iter().copied().map(mutant_json).collect();
    let artifacts = dir.join("artifacts");
    fs::create_dir_all(artifacts.join("mutants-plan"))?;
    fs::create_dir_all(artifacts.join("mutants-diff"))?;
    let list = if json.is_empty() {
        String::new()
    } else {
        format!("[{}]", json.join(","))
    };
    fs::write(artifacts.join("mutants-plan").join("list.json"), list)?;
    fs::write(
        artifacts.join("mutants-diff").join("pr.diff"),
        "diff --git a/src/m.rs b/src/m.rs\n",
    )?;
    let mut jobs = vec![
        r#"{"name":"plan","conclusion":"success"}"#.to_owned(),
        r#"{"name":"warm-aarch64","conclusion":"skipped"}"#.to_owned(),
    ];
    if shards == 0 {
        jobs.push(format!(r#"{{"name":"{job_name}","conclusion":"skipped"}}"#));
    } else {
        let caught = r#""summary":"CaughtMutant","log_path":"log/m.log""#;
        let entries: Vec<String> = json
            .iter()
            .map(|one| format!(r#"{{"scenario":{{"Mutant":{one}}},{caught}}}"#))
            .collect();
        let baseline = r#"{"scenario":"Baseline","summary":"Success"}"#;
        let outcomes = format!(
            r#"{{"cargo_mutants_version":"27.1.0","outcomes":[{baseline},{}],"total_mutants":{}}}"#,
            entries.join(","),
            json.len()
        );
        for leg in legs_of(block) {
            let folder = artifacts.join(leg.expand(&artifact_name));
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("outcomes.json"), &outcomes)?;
            let name = leg.expand(&job_name);
            jobs.push(format!(r#"{{"name":"{name}","conclusion":"success"}}"#));
        }
    }
    fs::write(dir.join("jobs.json"), format!("[{}]", jobs.join(",")))?;
    let settings = dir.join("settings.yml");
    fs::write(&settings, text)?;
    Ok(settings)
}

/// The plan's output, the matrix and the verdict are three readers of one lane. Story: a pull
/// request of 0, 1, 8, 9, 89 or 300 mutants runs the lane as the workflow writes it, every
/// machine ending success under the name its matrix gives; the verdict, reading the same
/// settings, must pass it and count exactly the shards the plan wrote.
#[test]
fn the_plan_the_matrix_and_the_verdict_agree_on_every_sample_size() -> Check {
    let lane = Lane::read()?;
    let block = job(&lane.text, "shard")?;
    let mut draw = Draw(0x4944);
    for count in [0_usize, 1, 2, 7, 8, 9, 89, 300] {
        let pull = pull_of(&mut draw);
        let tree = planned(&lane, count, &pull)?.0;
        let kept = if count == 0 {
            Vec::new()
        } else {
            tree.listed()?
        };
        let shards: usize = tree.output("shards")?.parse()?;
        let dir = TempDir::new()?;
        let settings = write_run(&dir, &lane.text, &kept, shards, block)?;
        let args: Vec<OsString> = vec![
            OsString::from("verdict"),
            settings.into(),
            dir.join("artifacts").into(),
            dir.join("jobs.json").into(),
        ];
        let mut report = Vec::new();
        let passed = lgwks_larry::mutants::run(&args, &mut report)
            .map_err(|cause| format!("{count} mutants at {pull}: {cause}"))?;
        let report = String::from_utf8_lossy(&report).into_owned();
        assert!(passed, "{count} mutants at {pull}: {report}");
        let said = format!(
            "planned {} mutants in {shards} shard(s) on each of 2 architectures",
            kept.len()
        );
        assert!(
            report.contains(&said),
            "{count} mutants at {pull}: the verdict counts other machines than the plan: {report}"
        );
    }
    Ok(())
}

/// The plan job declares its outputs and the other jobs read them by name. Story: someone renames
/// `sample` in the step but not in the job's `outputs:` (or the shard still reads a deleted
/// `matrix`): GitHub hands the shard an empty string and nothing fails until a machine runs
/// `--shard ""`. Every output declared must be written and every output read must be declared.
#[test]
fn every_output_a_job_reads_is_one_the_plan_step_writes() -> Check {
    let lane = Lane::read()?;
    let plan = job(&lane.text, "plan")?;
    let declared: Vec<(&str, &str)> = plan
        .lines()
        .skip_while(|line| *line != "    outputs:")
        .skip(1)
        .map_while(|line| line.strip_prefix("      "))
        .filter_map(|line| line.split_once(": "))
        .filter_map(|(key, value)| {
            value
                .strip_prefix("${{ steps.plan.outputs.")
                .and_then(|rest| rest.strip_suffix(" }}"))
                .map(|step_key| (key, step_key))
        })
        .collect();
    assert!(!declared.is_empty(), "the plan job declares no outputs");
    let tree = planned(&lane, 12, PULL)?.0;
    for &(key, step_key) in &declared {
        assert_eq!(
            key, step_key,
            "the job output {key} reads the step's {step_key}"
        );
        tree.output(step_key)?;
    }
    let names: BTreeSet<&str> = declared.iter().map(|pair| pair.0).collect();
    for name in referenced(&lane.text) {
        assert!(
            names.contains(name),
            "a job reads needs.plan.outputs.{name}, which the plan never declares"
        );
    }
    Ok(())
}

/// What the Director and the shard job read after the plan step, whole. Story: a repository with a
/// root `build.rs`, a stale `pr.diff` and `list.json`, an earlier step's output and a base branch
/// named like a shell command: the plan must glob nothing, run nothing, replace both files, keep
/// the earlier output, add its three, and print one line plus the mutants it judged.
#[test]
fn the_plan_step_leaves_exactly_what_its_readers_need() -> Check {
    let lane = Lane::read()?;
    let tree = Tree::new(17, "earlier=1\n")?;
    tree.put_work("pr.diff", "stale diff\n")?;
    tree.put_work("list.json", "[stale]")?;
    tree.put_work("build.rs", "fn main() {}\n")?;
    tree.put_work("lib.rs", "pub fn a() {}\n")?;
    let diff = "diff --git a/src/m.rs b/src/m.rs\n+changed\n";
    tree.put("git_out", diff)?;
    let base = "feat/a b$(touch PWNED1)`touch PWNED2`;touch PWNED3";
    let ran = tree.plan(&lane, Some(PULL), base)?;
    assert_eq!(ran.code, Some(0), "the plan step: {}", ran.stderr);
    assert_eq!(ran.stderr, "", "the plan step printed to standard error");
    let kept = tree.listed()?;
    assert_spread(&kept, 17, PULL);
    let first = kept.first().copied().ok_or("the sample is empty")?;
    assert_eq!(
        tree.outputs()?,
        vec![
            "earlier=1".to_owned(),
            format!("count={}", kept.len()),
            "shards=1".to_owned(),
            format!("sample={first}/3"),
        ],
        "the outputs keep the earlier step's line and add the plan's three"
    );
    let log: Vec<&str> = ran.stdout.lines().collect();
    let said = format!(
        "mutants on the changed lines: 17, judged: {} (sample {first}/3) on each of 2 architectures",
        kept.len()
    );
    assert_eq!(
        log.first().copied(),
        Some(said.as_str()),
        "the log's first line"
    );
    let names: Vec<String> = kept.iter().copied().map(mutant_name).collect();
    let judged: Vec<String> = log.iter().skip(1).map(|line| (*line).to_owned()).collect();
    assert_eq!(
        judged, names,
        "the log then names each judged mutant and nothing else"
    );
    assert_eq!(
        tree.get("work/pr.diff")?,
        diff,
        "pr.diff is the diff git printed"
    );
    let cargo = tree.get("cargo_calls")?;
    for call in cargo.lines() {
        for flag in [
            "--workspace",
            "--in-diff pr.diff",
            "--list",
            "--json",
            "--cargo-arg=--locked",
        ] {
            assert!(call.contains(flag), "a listing lacks {flag}: {call}");
        }
    }
    assert!(
        cargo.contains(&format!("--shard {first}/3 --sharding round-robin")),
        "the sample is listed by the class the outputs name: {cargo}"
    );
    let calls = tree.get("git_calls")?;
    let args: Vec<&str> = calls.lines().collect();
    let range = format!("origin/{base}...HEAD");
    assert!(
        args.contains(&"-M")
            && args.contains(&range.as_str())
            && args.iter().rev().nth(1).copied() == Some("*.rs")
            && !args.contains(&"--no-renames"),
        "git got the rename-aware range and the literal pathspec: {args:?}"
    );
    let mut work: Vec<String> = fs::read_dir(tree.dir.join("work"))?
        .map(|entry| entry.map(|found| found.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()?;
    work.sort();
    assert_eq!(
        work,
        ["build.rs", "lib.rs", "list.json", "pr.diff"],
        "the step leaves the diff and the list and touches nothing else"
    );
    for place in [
        "PWNED1",
        "PWNED2",
        "PWNED3",
        "work/PWNED1",
        "work/PWNED2",
        "work/PWNED3",
    ] {
        assert!(
            !tree.dir.join(place).exists(),
            "a command ran and made {place}"
        );
    }
    Ok(())
}

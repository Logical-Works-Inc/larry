//! The mutation verdict as the repository's own gate runs it after `larry mutants` left the
//! binary (Director 2026-12-02, larry#903): the judged run is named to the library, not read from
//! a shell, so a shell can no longer change a verdict; a `gh` that lies is a refusal, never a
//! pass; and the workflow that judges a pull request still calls a test that exists and reads
//! what the workflow sets.
//!
//! Source: ADR 0098 (the lane's one verdict, which fails closed), CWE-88 (a value on a command
//! line), CWE-807 (a decision taken on an input an outsider sets) and GitHub's `workflow_run`
//! trust model. Requirement proved: what a developer exports in a shell never passes the
//! lane, and what the workflow judges is the run it names.

#[path = "support/mutants_case.rs"]
mod mutants_case;
#[path = "support/temp_dir.rs"]
mod temp_dir;
#[path = "support/wide_lane.rs"]
mod wide_lane;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use lgwks_larry::mutants::Source;
use lgwks_std::seeded::Seeded;
use mutants_case::{
    Check, Run, judge, judge_named, link, mutant, no_mutants, outcomes, published, read,
    write_honest,
};
use temp_dir::TempDir;
use wide_lane::wide;

/// The artifacts one page of the download holds.
const PAGE: usize = 100;

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The verdict the workflow runs reads its source from the process, and a whole run judged with
/// none named asks `gh` nothing and passes: the control for every refusal below. A malformed
/// `REPO` or `RUN_ID` is refused by name before any judging (ADR 0098 fails closed).
#[test]
fn a_whole_run_with_no_source_named_passes_through_the_workflow_verdict() -> Check {
    let settings = read(".github/workflows/mutants.yml")?;
    let dir = TempDir::new()?;
    let path = write_honest(&dir, &no_mutants(), &settings)?;
    let judged = judge(&path, &dir)?;
    assert!(
        judged.status.success(),
        "a whole run asks no gh: {}",
        String::from_utf8_lossy(&judged.stderr)
    );
    Ok(())
}

/// `owner/name` in the characters GitHub allows, neither part an option, by the written rule.
fn names_a_repository(text: &str) -> bool {
    let mut parts = text.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let fit = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '.' | '_' | '-'))
    };
    fit(owner) && fit(name)
}

/// One piece of a name, drawn from `of`.
fn pick(rng: &mut Seeded, of: &[&'static str]) -> Check<&'static str> {
    let at = usize::try_from(rng.below(u64::try_from(of.len())?)?)?;
    Ok(*of.get(at).ok_or("a piece")?)
}

/// What a person pastes into `REPO` and `RUN_ID`: trailing newlines, zero-width spaces, the
/// digits of another script, a URL, an option, a space. Only `owner/name` and a run number name a
/// source, and nothing else reaches a command line; 600 seeded draws against the written rule.
#[test]
fn sim_only_a_repository_and_a_run_number_name_a_source() -> Check {
    let mut rng = Seeded::from_seed(0x0903_0098);
    let owners = [
        "o",
        "Logical-Works-Inc",
        "a.b",
        "-o",
        "o ",
        "",
        "..",
        "o\n",
        "o\u{200b}",
        "\u{ff4f}",
        "o%2f",
        "o;x",
        "o\"",
        "o\\",
        "$(x)",
    ];
    let names = [
        "r",
        "larry",
        "c_d-e",
        "",
        "-r",
        "r\n",
        "r\r\n",
        "r\u{200b}",
        "r/s",
        "r s",
        "r\u{0}",
        "\u{e9}",
        "--help",
        ".",
    ];
    let runs = [
        "7",
        "0",
        "45502499188",
        "007",
        "",
        " 7",
        "7 ",
        "7\n",
        "-7",
        "+7",
        "7; true",
        "x",
        "\u{663}",
        "\u{ff17}",
        "1e3",
        "99999999999999999999999999999999",
    ];
    let (mut named, mut refused) = (0_u32, 0_u32);
    for draw in 0..600_u32 {
        let repo = format!("{}/{}", pick(&mut rng, &owners)?, pick(&mut rng, &names)?);
        let run = pick(&mut rng, &runs)?;
        let want = names_a_repository(&repo)
            && !run.is_empty()
            && run.chars().all(|digit| digit.is_ascii_digit());
        let got = Source::new(&repo, run, "gh").is_some();
        assert_eq!(got, want, "draw {draw}: {repo:?} {run:?}");
        if got {
            named = named.saturating_add(1);
        } else {
            refused = refused.saturating_add(1);
        }
    }
    assert!(
        named >= 10 && refused >= 100,
        "{named} named, {refused} refused"
    );
    Ok(())
}

/// Every path under `dir`, sorted.
fn tree_listing(dir: &Path) -> Check<Vec<String>> {
    let mut seen = Vec::new();
    let mut pending: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            seen.push(path.display().to_string());
        }
    }
    seen.sort_unstable();
    Ok(seen)
}

/// The `gh` a verdict job trusts to fetch what a cut page left out may fail, may succeed having
/// fetched nothing, may leave an empty folder, may hand back another shard's outcomes (a replay),
/// a file or a link where a folder goes: every one is a refusal that fails closed on the cut run,
/// and none is a pass. Bug caught: a fetch whose exit status is taken for its content lets a lying
/// or broken `gh` pass a lane that nobody judged.
#[test]
fn a_gh_that_lies_about_what_it_fetched_never_passes_the_lane() -> Check {
    let settings = wide(&read(".github/workflows/mutants.yml")?);
    assert!(
        published(&settings, "MUTANTS_MAX_SHARDS")? >= 56,
        "the lane admits the 56 shards this run uploads"
    );
    let run = Run {
        mutants: (0..112).map(mutant).collect(),
        x86: vec!["CaughtMutant"; 112],
        arm: vec!["CaughtMutant"; 112],
        per: 2,
    };
    let liars: [(&str, &str); 5] = [
        ("exits 0 and fetches nothing", "exit 0\n"),
        ("exits 0 with an empty folder", "mkdir -p \"$9\"\nexit 0\n"),
        (
            "hands back shard 0's outcomes for every shard",
            "exec /bin/cp -R \"$base/replay\" \"$9\"\n",
        ),
        (
            "hands back a file where a folder goes",
            "printf '{}' > \"$9\"\nexit 0\n",
        ),
        (
            "hands back a link where a folder goes",
            "exec /bin/cp -R \"$base/replay-link\" \"$9\"\n",
        ),
    ];
    for (story, body) in liars {
        let dir = TempDir::new()?;
        let path = write_honest(&dir, &run, &settings)?;
        let mut names: Vec<String> = fs::read_dir(dir.join("artifacts"))?
            .map(|entry| entry.map(|found| found.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        names.sort_unstable();
        fs::create_dir(dir.join("remote"))?;
        fs::create_dir(dir.join("bin"))?;
        let mut left_out = Vec::new();
        while names.len() > PAGE {
            let name = names.pop().ok_or("an artifact to leave out")?;
            fs::rename(
                dir.join("artifacts").join(&name),
                dir.join("remote").join(&name),
            )?;
            left_out.push(name);
        }
        fs::create_dir(dir.join("replay"))?;
        fs::write(
            dir.join("replay/outcomes.json"),
            outcomes(&run, &run.x86, &[0, 1], None),
        )?;
        link(&dir.join("replay"), &dir.join("replay-link"))?;
        let gh = dir.join("bin/gh");
        let script = format!(
            "#!/bin/sh\nbase=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nprintf '%s\\n' \"$*\" >> \"$base/asked.log\"\n{body}"
        );
        fs::write(&gh, script)?;
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
        let before = tree_listing(&dir.join("artifacts"))?;
        let judged = judge_named(&path, &dir, "o/r", "7", &gh);
        let said = String::from_utf8_lossy(&judged.stderr).into_owned();
        let printed = String::from_utf8_lossy(&judged.stdout).into_owned();
        assert_eq!(judged.status.code(), Some(1), "{story}: {said} {printed}");
        assert!(said.contains("(fail closed)"), "{story}: {said}");
        assert!(
            !printed.contains("verdict: pass"),
            "{story}: a pass was printed"
        );
        let asked = fs::read_to_string(dir.join("asked.log"))?;
        assert!(
            asked.lines().count() <= left_out.len(),
            "{story}: gh was asked {} times for {} artifacts",
            asked.lines().count(),
            left_out.len()
        );
        let after = tree_listing(&dir.join("artifacts"))?;
        assert!(
            before.iter().all(|held| after.contains(held)),
            "{story}: what the page held was changed"
        );
    }
    Ok(())
}

/// The word that follows `marker` in `text`, up to the next space or newline.
fn word_after<'text>(text: &'text str, marker: &str) -> Option<&'text str> {
    let (_, rest) = text.split_once(marker)?;
    rest.split([' ', '\n', '\r'])
        .next()
        .filter(|word| !word.is_empty())
}

/// The workflow that judges every mutation run calls one test by name and tells it where the run
/// is by variables; a test renamed, or a variable the test reads and the workflow does not set,
/// turns the job into a run of zero tests or of a local fixture, which pass. The name must be one
/// test of the gate file and the variables the test reads must each be set by the workflow. Bug
/// caught: `cargo test <filter>` that matches no test exits 0, so the rename of one function
/// makes every pull request's mutation lane green.
#[test]
fn the_verdict_workflow_calls_a_test_that_exists_and_sets_what_it_reads() -> Check {
    let workflow = fs::read_to_string(root().join(".github/workflows/mutants-verdict.yml"))?;
    let gates = fs::read_to_string(root().join("tests/repository_gates.rs"))?;
    let called = word_after(&workflow, "--test repository_gates ")
        .ok_or("the workflow runs no named test of repository_gates")?;
    let declared = format!("#[test]\nfn {called}(");
    assert_eq!(
        gates.matches(&declared).count(),
        1,
        "the workflow calls `{called}`, which tests/repository_gates.rs does not declare once"
    );
    let mut read: Vec<&str> = gates
        .split("\"LARRY_MUTANTS_")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    read.sort_unstable();
    read.dedup();
    assert!(
        read.len() >= 3,
        "the test reads the settings, artifacts and jobs: {read:?}"
    );
    for suffix in read {
        let set = format!("LARRY_MUTANTS_{suffix}: ");
        assert!(
            workflow.contains(&set),
            "the test reads LARRY_MUTANTS_{suffix} and the workflow never sets it: a missing one is judged against a local fixture"
        );
    }
    Ok(())
}

/// A stand-in `cargo mutants --list` over the mutants in `all`, one a line: `--shard k/n` keeps
/// every n-th from the k-th, as cargo-mutants 27.1.0's `Sharding::RoundRobin` does, and an empty
/// list prints nothing. A shard in any other order is refused.
const CARGO: &str = r#"#!/bin/sh
base=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
k=0 n=1 order=none sharded=
while [ $# -gt 0 ]; do
  case "$1" in
    --shard) sharded=1; k=${2%/*}; n=${2#*/}; shift ;;
    --sharding) order=$2; shift ;;
  esac
  shift
done
if [ -n "$sharded" ] && [ "$order" != round-robin ]; then exit 9; fi
[ -s "$base/all" ] || exit 0
awk -v k="$k" -v n="$n" 'BEGIN { printf "[" } (NR - 1) % n == k { printf "%s%s", s, $0; s = "," } END { print "]" }' "$base/all"
"#;

/// What the plan step gave for one pull request: the mutants it listed, by index, and its outputs.
#[derive(Debug, PartialEq, Eq)]
struct Planned {
    /// Each sampled mutant's place among all of them.
    sampled: Vec<usize>,
    /// The step's `GITHUB_OUTPUT`.
    outputs: String,
}

/// Runs the plan job's list step, cut from the workflow, as the runner does for a pull request of
/// `count` mutants at `head`.
fn planned(count: usize, head: &str) -> Check<Planned> {
    let text = read(".github/workflows/mutants.yml")?;
    let (_, step) = text
        .split_once("      - name: List the mutants on the changed lines\n")
        .ok_or("mutants.yml has no list step")?;
    let (_, block) = step
        .split_once("        run: |\n")
        .ok_or("the list step has no run block")?;
    let script: Vec<&str> = block
        .lines()
        .map_while(|line| line.strip_prefix("          "))
        .collect();
    let dir = TempDir::new()?;
    let bin = dir.join("bin");
    fs::create_dir(&bin)?;
    for (name, body) in [("cargo", CARGO), ("git", "#!/bin/sh\nexit 0\n")] {
        fs::write(bin.join(name), body)?;
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755))?;
    }
    fs::write(dir.join("step.sh"), script.join("\n"))?;
    let all: Vec<String> = (0..count).map(mutant).collect();
    fs::write(dir.join("all"), all.join("\n"))?;
    fs::write(dir.join("outputs"), "")?;
    let mut run = Command::new("bash");
    run.arg("-e")
        .arg(dir.join("step.sh"))
        .current_dir(dir.path())
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("GITHUB_OUTPUT", dir.join("outputs"))
        .env("BASE_REF", "main")
        .env("HEAD_SHA", head);
    for name in [
        "MUTANTS_MAX_SHARDS",
        "MUTANTS_PER_SHARD",
        "MUTANTS_SHARD_CAPACITY",
    ] {
        run.env(name, published(&text, name)?.to_string());
    }
    let ran = run.output()?;
    if !ran.status.success() {
        return Err(format!(
            "{count} at {head}: {}",
            String::from_utf8_lossy(&ran.stderr)
        )
        .into());
    }
    let listed = fs::read_to_string(dir.join("list.json"))?;
    Ok(Planned {
        sampled: (0..count)
            .filter(|&index| all.get(index).is_some_and(|one| listed.contains(one)))
            .collect(),
        outputs: fs::read_to_string(dir.join("outputs"))?,
    })
}

/// Source: larry#944, the Director's order of 2026-12-21 ("10-20x reduction in compute usage") and
/// run 50734540784, where 89 mutants took 90 machines and 656 job minutes. Requirement: whatever a
/// pull request's size, the plan asks for one shard of at most 12 mutants, spread from its first
/// changed lines to its last, and the head commit alone picks them.
#[test]
fn a_pull_request_of_any_size_is_one_shard_of_a_spread_sample() -> Check {
    let heads = ["00000000aa", "00000001aa", "7fffffffaa", "ffffffffaa"];
    for count in [0_usize, 1, 11, 12, 13, 24, 25, 89, 288, 1_500] {
        let step = count.div_ceil(12).max(1);
        for head in heads {
            let plan = planned(count, head)?;
            let kept = plan.sampled.len();
            assert!(
                kept <= 12 && kept >= count.min(6),
                "{count} mutants at {head} keep {kept}"
            );
            assert!(
                plan.sampled
                    .windows(2)
                    .all(|pair| matches!(*pair, [one, next] if next == one.saturating_add(step)))
                    && plan.sampled.first().is_none_or(|&first| first < step)
                    && plan
                        .sampled
                        .last()
                        .is_none_or(|&last| last.saturating_add(step) >= count),
                "{count} mutants at {head} are not sampled evenly: {:?}",
                plan.sampled
            );
            assert!(
                plan.outputs.contains(&format!("count={kept}\n"))
                    && plan
                        .outputs
                        .contains(&format!("shards={}\n", usize::from(count > 0))),
                "{count} mutants at {head} are one shard at most: {}",
                plan.outputs
            );
        }
    }
    let first = planned(89, "00000000aa")?;
    assert_eq!(first, planned(89, "00000000aa")?, "one commit, one sample");
    assert_ne!(
        first.sampled,
        planned(89, "00000001aa")?.sampled,
        "the next push judges other mutants"
    );
    Ok(())
}

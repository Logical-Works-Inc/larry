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

#[cfg(unix)]
use crate::mutants_case;
#[cfg(unix)]
use crate::temp_dir;
#[cfg(unix)]
use crate::wide_lane;

use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use lgwks_larry::mutants::Source;
use lgwks_std::seeded::Seeded;
#[cfg(unix)]
use mutants_case::{
    Run, judge, judge_named, link, mutant, no_mutants, outcomes, published, read, write_honest,
};
#[cfg(unix)]
use temp_dir::TempDir;
#[cfg(unix)]
use wide_lane::wide;

/// Failures propagate instead of panicking.
type Check<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The artifacts one page of the download holds.
#[cfg(unix)]
const PAGE: usize = 100;

/// The repository root.
fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The verdict the workflow runs reads its source from the process, and a whole run judged with
/// none named asks `gh` nothing and passes: the control for every refusal below. A malformed
/// `REPO` or `RUN_ID` is refused by name before any judging (ADR 0098 fails closed).
#[cfg(unix)]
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
#[cfg(unix)]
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
#[cfg(unix)]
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
        link(dir.join("replay"), dir.join("replay-link"))?;
        let gh = dir.join("bin/gh");
        let script = format!(
            "#!/bin/sh\nbase=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nprintf '%s\\n' \"$*\" >> \"$base/asked.log\"\n{body}"
        );
        fs::write(&gh, script)?;
        fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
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

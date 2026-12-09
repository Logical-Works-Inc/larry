//! The mutation lane's verdict over a run whose artifact download was cut (larry#463). Source:
//! `actions/download-artifact` v4.3.0 lists one page of 100 artifacts; the run for #462
//! (45502499188) uploaded 114 and was refused with 98 outcomes for 56 shards. Requirement: in
//! the verdict job (`REPO`, `RUN_ID`) the shipped binary fetches what the page left out through
//! `gh run download`, whose list is paged, and judges the whole run; whatever it cannot fetch
//! still fails closed. The `gh` here is a stand-in that copies from a directory.

use crate::mutants_case;
use crate::rng;
use crate::temp_dir;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Output;

use mutants_case::{
    Check, Run, child, judge, link, mutant, no_mutants, published, read, write_honest,
};
use rng::Rng;
use temp_dir::TempDir;

/// `gh run download <run> --repo <repo> --name <name> --dir <dir>`, from a directory.
const GH: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\n[ -e \"$FAKE_REMOTE/$7\" ] || exit 1\nexec /bin/cp -R \"$FAKE_REMOTE/$7\" \"$9\"\n";
/// The artifacts one page of the download holds.
const PAGE: usize = 100;
/// The refusal of a run name the verdict will not hand to `gh`.
const UNNAMED: &str = "REPO or RUN_ID does not name a judged run";

/// One valid run whose download left all but a page of artifacts on the far side.
struct Cut {
    /// The case's directory.
    dir: TempDir,
    /// The settings it is judged against.
    settings: PathBuf,
    /// The artifacts the download left out.
    left_out: BTreeSet<String>,
}

impl Cut {
    /// Writes `run` and moves seeded artifacts to the far side until one page is left.
    fn new(run: &Run, settings: &str, rng: &mut Rng) -> Check<Self> {
        let dir = TempDir::new()?;
        let path = write_honest(&dir, run, settings)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(dir.join("artifacts"))? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort_unstable();
        fs::create_dir(dir.join("remote"))?;
        fs::create_dir(dir.join("bin"))?;
        let gh = dir.join("bin/gh");
        fs::write(&gh, GH)?;
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
        let mut left_out = BTreeSet::new();
        while names.len() > PAGE {
            let name = names.swap_remove(rng.index(u32::try_from(names.len())?)?);
            fs::rename(
                dir.join("artifacts").join(&name),
                dir.join("remote").join(&name),
            )?;
            left_out.insert(name);
        }
        Ok(Self {
            dir,
            settings: path,
            left_out,
        })
    }

    /// The shipped binary as the verdict job runs it, naming the judged run.
    fn judge(&self, repo: &str, run: &str) -> Check<Output> {
        let artifacts = self.dir.join("artifacts");
        let jobs = self.dir.join("jobs.json");
        Ok(child(&[
            "mutants".as_ref(),
            "verdict".as_ref(),
            self.settings.as_os_str(),
            artifacts.as_os_str(),
            jobs.as_os_str(),
        ])
        .env("REPO", repo)
        .env("RUN_ID", run)
        .env("PATH", self.dir.join("bin"))
        .env("FAKE_REMOTE", self.dir.join("remote"))
        .env("FAKE_LOG", self.dir.join("asked.log"))
        .output()?)
    }

    /// Each command line `gh` was run with.
    fn asked(&self) -> Check<Vec<String>> {
        match fs::read_to_string(self.dir.join("asked.log")) {
            Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(cause) => Err(cause.into()),
        }
    }

    /// The first outcomes artifact the download left out.
    fn left_out_outcomes(&self) -> Check<&str> {
        Ok(self
            .left_out
            .iter()
            .find(|name| name.starts_with("mutants-outcomes-"))
            .ok_or("no outcomes artifact was left out")?)
    }
}

/// The last line the binary printed.
fn last(output: &Output) -> Check<String> {
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .last()
        .ok_or("the binary printed nothing")?
        .to_owned())
}

/// Requires a refusal that names `why`, fail closed.
fn refused(output: &Output, why: &str) -> Check {
    let said = String::from_utf8_lossy(&output.stderr);
    if output.status.code() != Some(1) || !said.contains(why) || !said.contains("(fail closed)") {
        return Err(format!("wanted {why:?}, got {:?}: {said}", output.status.code()).into());
    }
    Ok(())
}

/// The lane's published numbers with the sizing of ADR 0066: a download is cut at a page of 100
/// artifacts only above 49 shards, which the present 30-shard cap (ADR 0266) never plans, and the
/// verdict still fetches what a page leaves out, so these journeys publish the older sizing.
fn paged_settings() -> Check<String> {
    Ok(read(".github/workflows/mutants.yml")?
        .replacen("MUTANTS_PER_SHARD: 10", "MUTANTS_PER_SHARD: 2", 1)
        .replacen("MUTANTS_MAX_SHARDS: 30", "MUTANTS_MAX_SHARDS: 96", 1)
        .replacen("MUTANTS_SHARD_CAPACITY: 10", "MUTANTS_SHARD_CAPACITY: 3", 1))
}

/// A run of `count` mutants, a seeded share of them missed on both architectures.
fn drawn(count: usize, settings: &str, rng: &mut Rng) -> Check<Run> {
    let per = count
        .div_ceil(published(settings, "MUTANTS_MAX_SHARDS")?)
        .max(published(settings, "MUTANTS_PER_SHARD")?);
    let share = rng.index(10)?;
    let mut sides = Vec::new();
    for _ in 0..count {
        sides.push(if rng.index(10)? < share {
            "MissedMutant"
        } else {
            "CaughtMutant"
        });
    }
    Ok(Run {
        mutants: (0..count).map(mutant).collect(),
        x86: sides.clone(),
        arm: sides,
        per,
    })
}

#[test]
fn the_verdict_fetches_the_artifacts_past_the_first_page() -> Check {
    let settings = paged_settings()?;
    let run = Run {
        mutants: (0..112).map(mutant).collect(),
        x86: vec!["CaughtMutant"; 112],
        arm: vec!["CaughtMutant"; 112],
        per: 2,
    };
    let cut = Cut::new(&run, &settings, &mut Rng(463))?;
    assert_eq!(cut.left_out.len(), 14, "56 shards upload 114 artifacts");
    let output = cut.judge("Logical-Works-Inc/larry", "45502499188")?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        last(&output)?,
        "verdict: pass: x86_64 caught 112 of 112 viable, aarch64 caught 112 of 112 viable, floor 60%"
    );
    let artifacts = cut.dir.join("artifacts");
    let mut want: Vec<String> = cut
        .left_out
        .iter()
        .filter(|name| name.as_str() != "mutants-diff")
        .map(|name| {
            format!(
                "run download 45502499188 --repo Logical-Works-Inc/larry --name {name} --dir {}",
                artifacts.join(name).display()
            )
        })
        .collect();
    let mut asked = cut.asked()?;
    want.sort_unstable();
    asked.sort_unstable();
    assert_eq!(asked, want, "one download for each artifact the plan names");
    Ok(())
}

#[test]
fn sim_a_cut_download_gets_the_verdict_of_the_whole_run() -> Check {
    let settings = paged_settings()?;
    let mut codes = BTreeSet::new();
    for seed in 0..16 {
        let mut rng = Rng(seed);
        let count = rng.index(40)?.saturating_add(PAGE);
        let run = drawn(count, &settings, &mut rng)?;
        let whole_dir = TempDir::new()?;
        let path = write_honest(&whole_dir, &run, &settings)?;
        let whole = judge(&path, &whole_dir)?;
        let cut = Cut::new(&run, &settings, &mut rng)?;
        let paged = cut.judge("a.b/c_d", "7")?;
        assert_eq!(
            (paged.status.code(), String::from_utf8_lossy(&paged.stdout)),
            (whole.status.code(), String::from_utf8_lossy(&whole.stdout)),
            "seed {seed}"
        );
        codes.insert(paged.status.code());
    }
    assert_eq!(
        codes,
        BTreeSet::from([Some(0), Some(2)]),
        "the seeds draw both verdicts"
    );
    Ok(())
}

#[test]
fn a_download_under_a_full_page_asks_nothing() -> Check {
    let settings = paged_settings()?;
    let mut rng = Rng(4);
    let cut = Cut::new(&drawn(10, &settings, &mut rng)?, &settings, &mut rng)?;
    let name = "mutants-outcomes-x86_64-0";
    // A shard that uploaded nothing, which `gh` could still be asked for: the download was
    // not cut, so the missing artifact is the run's own.
    fs::rename(
        cut.dir.join("artifacts").join(name),
        cut.dir.join("remote").join(name),
    )?;
    refused(
        &cut.judge("o/r", "7")?,
        "9 outcomes artifacts for 5 shard(s) on 2 architectures",
    )?;
    assert_eq!(cut.asked()?, Vec::<String>::new(), "nothing was asked");
    Ok(())
}

#[test]
fn what_the_page_left_out_and_cannot_be_fetched_fails_closed() -> Check {
    let settings = paged_settings()?;
    let mut rng = Rng(9);
    let run = drawn(112, &settings, &mut rng)?;

    let cut = Cut::new(&run, &settings, &mut rng)?;
    assert!(
        cut.left_out.contains("mutants-plan"),
        "this seed leaves the plan off the first page, so the plan is fetched too"
    );
    // Outside the verdict job nothing names a run: the cut download is judged as it stands.
    refused(
        &judge(&cut.settings, &cut.dir)?,
        "mutants-plan/list.json is missing",
    )?;
    for (repo, id) in [
        ("o/r", "7; true"),
        ("o/r", ""),
        ("-o/r", "7"),
        ("o", "7"),
        ("/r", "7"),
        ("o/", "7"),
        ("o/r/s", "7"),
        ("o /r", "7"),
    ] {
        refused(&cut.judge(repo, id)?, UNNAMED)?;
    }
    assert_eq!(cut.asked()?, Vec::<String>::new(), "nothing was asked");

    let far = cut.dir.join("remote").join(cut.left_out_outcomes()?);
    fs::rename(&far, cut.dir.join("aside"))?;
    refused(
        &cut.judge("o/r", "7")?,
        "could not be fetched: gh ended with",
    )?;

    let linked = Cut::new(&run, &settings, &mut rng)?;
    let far = linked.dir.join("remote").join(linked.left_out_outcomes()?);
    let aside = linked.dir.join("aside");
    fs::rename(&far, &aside)?;
    link(&aside, &far)?;
    refused(&linked.judge("o/r", "7")?, "is not a directory")?;

    let none = Cut::new(&no_mutants(), &settings, &mut rng)?;
    let output = none.judge("o/r", "7")?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        none.asked()?,
        Vec::<String>::new(),
        "a whole run asks nothing"
    );
    Ok(())
}

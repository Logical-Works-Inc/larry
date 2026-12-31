//! The verdict over the layout `actions/download-artifact` v8 leaves when its pattern matches one
//! artifact: the files land flat in the download directory, with no folder named for the artifact
//! (v4.3.0 always made one). Promise: a run that holds only one of its artifacts is never green
//! on the flat files, and only what `gh run download` can still fetch by name may complete it.

use crate::mutants_case;
use crate::temp_dir;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use mutants_case::{Check, Run, judge, judge_named, no_mutants, read, write_honest};
use temp_dir::TempDir;

/// `gh run download <run> --repo <repo> --name <name> --dir <dir>`, serving `remote/<name>`.
const GH: &str = "#!/bin/sh\nbase=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\n[ -e \"$base/remote/$7\" ] || exit 1\nexec /bin/cp -R \"$base/remote/$7\" \"$9\"\n";

/// Copies the files of `from` into `into`, which it makes.
fn copy_files(from: &Path, into: &Path) -> Check {
    fs::create_dir_all(into)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        fs::copy(entry.path(), into.join(entry.file_name()))?;
    }
    Ok(())
}

// Story: every artifact of a run but one is lost (a plan upload that failed, an expired shard,
// a deleted file), and the new downloader drops the survivor's files loose in the directory.
// Nobody may read a loose list.json or outcomes.json as a passed run.
#[test]
fn a_lone_artifact_landing_flat_is_never_green_by_itself() -> Check {
    let settings_text = read(".github/workflows/mutants.yml")?;
    let one = Run {
        mutants: vec![mutants_case::mutant(0)],
        x86: vec!["CaughtMutant"],
        arm: vec!["CaughtMutant"],
        per: 6,
    };
    for run in [no_mutants(), one] {
        let whole = TempDir::new()?;
        write_honest(&whole, &run, &settings_text)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(whole.join("artifacts"))? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.sort_unstable();
        for name in &names {
            let case = format!("{} mutants, only {name}", run.mutants.len());
            let dir = TempDir::new()?;
            let lone = whole.join("artifacts").join(name);
            copy_files(&lone, &dir.join("artifacts"))?;
            fs::copy(whole.join("jobs.json"), dir.join("jobs.json"))?;
            let settings = dir.join("settings.yml");
            fs::write(&settings, &settings_text)?;

            let alone = judge(&settings, &dir)?;
            let said = String::from_utf8_lossy(&alone.stderr);
            assert_eq!(alone.status.code(), Some(1), "{case}: {said}");
            assert!(said.contains("(fail closed)"), "{case}: {said}");

            // The verdict job: the run holds this one artifact and nothing else.
            copy_files(&lone, &dir.join("remote").join(name))?;
            fs::create_dir(dir.join("bin"))?;
            let gh = dir.join("bin/gh");
            fs::write(&gh, GH)?;
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
            let judged = judge_named(&settings, &dir, "owner/repo", "1", &gh);
            let said = String::from_utf8_lossy(&judged.stderr);
            // A plan of no mutants owes no shard: the one run a lone artifact can complete,
            // and the workflow cannot produce it (the diff is uploaded before the plan).
            if !(run.mutants.is_empty() && name == "mutants-plan") {
                assert_eq!(judged.status.code(), Some(1), "{case}: {said}");
                assert!(said.contains("(fail closed)"), "{case}: {said}");
            }

            // The reachable case: the plan's upload failed, so the plan job did too.
            if name == "mutants-diff" {
                let jobs = fs::read_to_string(dir.join("jobs.json"))?.replacen(
                    r#""plan","conclusion":"success""#,
                    r#""plan","conclusion":"failure""#,
                    1,
                );
                fs::write(dir.join("jobs.json"), jobs)?;
                let failed = judge_named(&settings, &dir, "owner/repo", "1", &gh);
                let said = String::from_utf8_lossy(&failed.stderr);
                assert_eq!(failed.status.code(), Some(1), "{case}: {said}");
                assert!(
                    said.contains("the plan job did not end success"),
                    "{case}: {said}"
                );
            }
        }
    }
    Ok(())
}

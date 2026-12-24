//! Seeded simulations of a child run until its caller says stop (larry#963).
//!
//! Source: CWE-400 (uncontrolled resource consumption), CWE-404 (improper resource release) and
//! git's `gitattributes(5)` (a smudge filter is a program git waits for with no bound). The
//! children are real: a shell that never exits, a descendant that outlives it, and a git whose
//! filter hangs.

use std::cell::Cell;
use std::path::Path;
use std::process::Command;

use lgwks_std::process::process_group_exists;
use lgwks_std::seeded::Seeded;

use super::{UNBOUNDED, recorded, status_until};
use crate::executor::ExecError;
use crate::executor::clones::reap;
use crate::executor::command::Owner;
use crate::executor::command::{Backoff, WITHDRAWN_SLICES};
use crate::executor::sim_tree::{Shape, origin, path_env, scratch, settings};
use crate::executor::workspace::Workspace;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Most asks a simulation waits for its child's word: a minute of slices, so a child that never
/// writes it fails the test and holds nothing.
const MOST_ASKS: usize = 2_400;

/// A shell running `script`.
fn shell(script: &str) -> Result<Command, SimError> {
    let mut command = Command::new("sh");
    command.args(["-c", script]).env("PATH", path_env()?);
    Ok(command)
}

/// The run every child here belongs to.
fn owner(state: &Path) -> Owner<'_> {
    Owner {
        state,
        task_id: "run",
    }
}

/// How many clones are on record under `state`.
fn on_record(state: &Path) -> std::io::Result<usize> {
    match std::fs::read_dir(state.join("clones")) {
        Ok(entries) => Ok(entries.count()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

/// The process id a child wrote whole to `path`, once it has.
fn written(path: &Path) -> Option<i32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.strip_suffix('\n')?.parse().ok()
}

/// A child that never exits, with a descendant that would outlive it, is ended with its whole
/// group at the refusal, and the refusal is the answer.
#[test]
fn sim_a_refusal_ends_the_child_and_its_whole_group() -> TestResult {
    for seed in [1_u64, 9, 0x0963, 0xDEAD_BEEF] {
        let mut rng = Seeded::from_seed(seed);
        let dir = scratch("until-group")?;
        let pid = dir.join("pid");
        let later = rng.index(4)?;
        let asks = Cell::new(0_usize);
        let waited = Cell::new(0_usize);
        let ended = status_until(
            &shell(&format!("sleep 300 & echo $$ > '{}'; wait", pid.display()))?,
            "sh",
            owner(&dir),
            &|| {
                if written(&pid).is_none() {
                    waited.set(waited.get().saturating_add(1));
                    return match waited.get() > MOST_ASKS {
                        true => Err(ExecError::StillRunning),
                        false => Ok(()),
                    };
                }
                asks.set(asks.get().saturating_add(1));
                if asks.get() > later {
                    return Err(ExecError::Cancelled);
                }
                Ok(())
            },
        );
        assert!(
            matches!(ended, Err(ExecError::Cancelled)),
            "seed {seed:#x}: {ended:?}"
        );
        assert_eq!(asks.get(), later.saturating_add(1), "seed {seed:#x}");
        let group = written(&pid).ok_or("the child wrote its id")?;
        assert!(!process_group_exists(group)?, "seed {seed:#x}: it survived");
        assert_eq!(on_record(&dir)?, 0, "seed {seed:#x}: a gone group's record");
    }
    Ok(())
}

/// A child that exits by itself gives its own status, and one whose caller already refuses, or
/// whose program is missing, never starts.
#[test]
fn sim_a_child_left_alone_gives_its_status_and_a_refused_one_never_starts() -> TestResult {
    let dir = scratch("until-status")?;
    for code in [0, 1, 7, 128] {
        let status = status_until(
            &shell(&format!("exit {code}"))?,
            "sh",
            owner(&dir),
            UNBOUNDED,
        )?;
        assert_eq!(status.code(), Some(code));
    }
    let marker = dir.join("ran");
    let refused = status_until(
        &shell(&format!("echo > '{}'", marker.display()))?,
        "sh",
        owner(&dir),
        &|| Err(ExecError::DeadlinePassed { deadline_ms: 5 }),
    );
    assert!(matches!(
        refused,
        Err(ExecError::DeadlinePassed { deadline_ms: 5 })
    ));
    assert!(!marker.try_exists()?, "a refused child ran");
    let absent = status_until(
        &Command::new(dir.join("no-git")),
        "git",
        owner(&dir),
        UNBOUNDED,
    );
    assert!(
        matches!(absent, Err(ExecError::Spawn { ref argv0, .. }) if argv0 == "git"),
        "{absent:?}"
    );
    Ok(())
}

/// Story: a repository's filter hangs while the task's clone is checked out. The deadline or the
/// owner's cancel ends git and the filter, the typed cause is the answer rather than a base that
/// could not be checked out, and no workspace is left.
#[test]
fn sim_a_clone_whose_filter_hangs_ends_at_the_refusal_and_leaves_nothing() -> TestResult {
    for cancelled in [false, true] {
        let state = scratch("until-clone-state")?;
        let root = scratch("until-clone-origin")?;
        let settings = settings(&state, Some("file.read,process.spawn"))?;
        let repository = origin(&settings, &root, 0x0963, Shape::Git)?.dir;
        let pid = state.join("filter-pid");
        // Git reads its settings from HOME, the state directory, and the attributes it names.
        let attributes = state.join("attributes");
        std::fs::write(&attributes, "* filter=hang\n")?;
        std::fs::write(
            state.join(".gitconfig"),
            format!(
                "[core]\n\tattributesFile = {}\n[filter \"hang\"]\n\trequired = true\n\tsmudge = \"ps -o pgid= -p $$ | tr -d ' ' > '{}'; sleep 300\"\n",
                attributes.display(),
                pid.display()
            ),
        )?;
        let waited = Cell::new(0_usize);
        let stop = || match (written(&pid), cancelled) {
            (None, _) if waited.replace(waited.get().saturating_add(1)) > MOST_ASKS => {
                Err(ExecError::StillRunning)
            }
            (None, _) => Ok(()),
            (Some(_), true) => Err(ExecError::Cancelled),
            (Some(_), false) => Err(ExecError::DeadlinePassed { deadline_ms: 40 }),
        };
        let made = Workspace::create(&state, &repository, "HEAD", "run", &path_env()?, &stop);
        let cause = made.err().ok_or("a hung filter never makes a workspace")?;
        assert!(
            matches!(
                (&cause, cancelled),
                (&ExecError::Cancelled, true)
                    | (&ExecError::DeadlinePassed { deadline_ms: 40 }, false)
            ),
            "{cause}"
        );
        let group = written(&pid).ok_or("the filter ran")?;
        assert!(!process_group_exists(group)?, "the filter survived");
        assert!(!state.join("ws").join("run").try_exists()?);
    }
    Ok(())
}

/// A long command asks the store twice a second, not forty times, a short one asks at its first
/// slice, and no two asks are further apart than the bound.
#[test]
fn sim_the_store_is_asked_at_gaps_that_double_to_the_bound() -> TestResult {
    let backoff = Backoff::default();
    let asked: Vec<u32> = (0..4_000_u32).filter(|_| backoff.due()).collect();
    assert_eq!(
        asked.get(..7),
        Some(&[0, 1, 3, 7, 15, 31, 51][..]),
        "the gaps double, then hold"
    );
    for pair in asked.windows(2) {
        let &[before, after] = pair else {
            return Err("a pair".into());
        };
        assert!(after.saturating_sub(before) <= WITHDRAWN_SLICES, "{pair:?}");
    }
    assert!(asked.len() <= 210, "{} asks in 100 s", asked.len());
    Ok(())
}

/// A child runs only once its group is on record: it reads its own record the moment it starts,
/// and a store that cannot take the record runs nothing (larry#1065).
#[test]
fn sim_a_child_runs_only_once_it_is_on_record() -> TestResult {
    let dir = scratch("until-record")?;
    let seen = shell(&format!(
        "test -e \"$(echo '{}'/clones/run@$$@*)\"",
        dir.display()
    ))?;
    for _ in 0..16 {
        let status = status_until(&seen, "sh", owner(&dir), UNBOUNDED)?;
        assert!(status.success(), "it ran before it was on record");
        assert_eq!(on_record(&dir)?, 0, "a child that ended left its record");
    }
    let shut = scratch("until-shut")?;
    std::fs::write(shut.join("clones"), b"a file where the records go")?;
    let ran = shut.join("ran");
    let refused = status_until(
        &shell(&format!("echo > '{}'", ran.display()))?,
        "sh",
        owner(&shut),
        UNBOUNDED,
    );
    assert!(matches!(refused, Err(ExecError::Reap(_))), "{refused:?}");
    assert!(!ran.try_exists()?, "a child off the record ran");
    Ok(())
}

/// A member that outlives the child, which its record could not reach once the child is gone, is
/// ended before the record goes, and the child's own status is still the answer (CWE-404).
#[test]
fn sim_a_member_that_outlives_its_child_is_ended_with_it() -> TestResult {
    let dir = scratch("until-member")?;
    let pid = dir.join("pid");
    for code in [0, 3] {
        let script = format!("sleep 300 & echo $$ > '{}'; exit {code}", pid.display());
        let status = status_until(&shell(&script)?, "sh", owner(&dir), UNBOUNDED)?;
        assert_eq!(status.code(), Some(code));
        let group = written(&pid).ok_or("the child wrote its id")?;
        assert!(!process_group_exists(group)?, "a member survived");
    }
    Ok(())
}

/// A child that cannot be released, here one started with no gate, is killed and reaped, and the
/// record it leaves is dropped by the next start.
#[test]
fn sim_a_child_that_cannot_be_released_is_killed_and_its_record_dropped() -> TestResult {
    let dir = scratch("until-ungated")?;
    let clock = crate::runtime::live_clock()?;
    let mut child = Command::new("sleep").arg("300").spawn()?;
    let pid = i32::try_from(child.id())?;
    let refused = recorded(&clock, &mut child, pid, "sleep", owner(&dir));
    assert!(
        matches!(refused, Err(ExecError::Spawn { .. })),
        "a child with no gate was released"
    );
    assert!(child.try_wait()?.is_some(), "the child was not reaped");
    assert_eq!(on_record(&dir)?, 1);
    reap(&clock, &dir, |_| false)?;
    assert_eq!(on_record(&dir)?, 0, "the next start drops it");
    Ok(())
}

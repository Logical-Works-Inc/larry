//! Seeded simulations of a child run until its caller says stop (larry#963).
//!
//! Source: CWE-400 (uncontrolled resource consumption), CWE-404 (improper resource release) and
//! git's `gitattributes(5)` (a smudge filter is a program git waits for with no bound). The
//! children are real: a shell that never exits, a descendant that outlives it, and a git whose
//! filter hangs.

use std::cell::Cell;
use std::path::Path;
use std::process::{Command, Stdio};

use lgwks_std::process::process_group_exists;
use lgwks_std::seeded::Seeded;

use super::super::{Backoff, WITHDRAWN_SLICES};
use super::{UNBOUNDED, status_until};
use crate::executor::ExecError;
use crate::executor::sim_tree::{Shape, origin, path_env, scratch, settings};
use crate::executor::workspace::Workspace;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Most asks a simulation waits for its child's word: a minute of slices, so a child that never
/// writes it fails the test and holds nothing.
const MOST_ASKS: usize = 2_400;

/// A shell running `script` with no stream of its caller's.
fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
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
            &mut shell(&format!("sleep 300 & echo $$ > '{}'; wait", pid.display())),
            "sh",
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
    }
    Ok(())
}

/// A child that exits by itself gives its own status, and one whose caller already refuses, or
/// whose program is missing, never starts.
#[test]
fn sim_a_child_left_alone_gives_its_status_and_a_refused_one_never_starts() -> TestResult {
    let dir = scratch("until-status")?;
    for code in [0, 1, 7, 128] {
        let status = status_until(&mut shell(&format!("exit {code}")), "sh", UNBOUNDED)?;
        assert_eq!(status.code(), Some(code));
    }
    let marker = dir.join("ran");
    let refused = status_until(
        &mut shell(&format!("echo > '{}'", marker.display())),
        "sh",
        &|| Err(ExecError::DeadlinePassed { deadline_ms: 5 }),
    );
    assert!(matches!(
        refused,
        Err(ExecError::DeadlinePassed { deadline_ms: 5 })
    ));
    assert!(!marker.try_exists()?, "a refused child ran");
    let absent = status_until(&mut Command::new(dir.join("no-git")), "git", UNBOUNDED);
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

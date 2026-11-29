//! Faults of the filesystem under a confinement (larry#635): a state directory that cannot
//! be resolved, a name no profile can carry, and probe files planted or refused between the
//! check and the use. Requirement: a confinement that cannot be built or proven is a typed
//! refusal, never a command run bare (ADR 0046). Sources: landlock(7), sandbox-exec(1),
//! CWE-280 (insufficient permissions mishandled), CWE-367 (time of check, time of use),
//! CWE-150 (control bytes in a profile).

use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use lgwks_std::seeded::Seeded;

use super::{Confine, ConfineError, Platform, confined, layout};
use crate::executor::ExecError;
use crate::executor::sim_tree::path_env;
use crate::sim_error::SimError;

/// What every simulation returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The mode `path` is given while `during` runs, then 0o755 again, so the scratch
/// guard can remove it.
fn under_mode<T>(path: &Path, mode: u32, during: impl FnOnce() -> T) -> io::Result<T> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    let out = during();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(out)
}

/// The path and the kind a [`ConfineError::Path`] names.
fn path_fault<T: std::fmt::Debug>(
    result: Result<T, ConfineError>,
) -> Result<(PathBuf, io::ErrorKind), String> {
    match result {
        Err(ConfineError::Path { path, source }) => Ok((path, source.kind())),
        other => Err(format!("expected a path refusal, got {other:?}")),
    }
}

/// A state directory, tree or scratch directory that is not there, or that sits behind an
/// ancestor the executor may not search, refuses naming the path. No profile is built over a
/// path the kernel was never asked to resolve.
#[test]
fn sim_confine_an_unresolvable_path_is_refused_naming_it() -> TestResult {
    let (root, state, tree, tmp) = layout("unresolved", "w")?;
    let gone = root.join("gone");
    for (state, tree, tmp) in [(&gone, &tree, &tmp), (&state, &tree, &gone)] {
        assert_eq!(
            path_fault(confined(Platform::host(), state, tree, tmp))?,
            (gone.clone(), io::ErrorKind::NotFound)
        );
    }
    let refused = under_mode(&state, 0o000, || {
        confined(Platform::host(), &state, &tree, &tmp)
    })?;
    assert_eq!(
        path_fault(refused)?,
        (tree.clone(), io::ErrorKind::PermissionDenied)
    );
    confined(Platform::host(), &state, &tree, &tmp)?;
    Ok(())
}

/// A tree with no parent has no session copy to leave readable, and each platform is
/// named as a refusal names it.
#[test]
fn sim_confine_a_tree_with_no_parent_is_refused() -> TestResult {
    let (_root, state, _tree, tmp) = layout("rootless", "w")?;
    for platform in [Platform::Macos, Platform::Linux] {
        assert_eq!(
            path_fault(confined(platform, &state, Path::new("/"), &tmp))?,
            (PathBuf::from("/"), io::ErrorKind::NotFound)
        );
    }
    assert_eq!(
        [Platform::Macos, Platform::Linux, Platform::Other].map(Platform::name),
        ["macos", "linux", "this platform"]
    );
    Ok(())
}

/// A directory named with a control byte (a file system takes any byte but `/` and
/// NUL) never reaches a Seatbelt profile; a newline never reaches a Landlock rule.
#[test]
fn sim_confine_a_control_byte_in_a_name_never_builds_a_confinement() -> TestResult {
    let controls: Vec<u8> = (1..=8).chain(11..=31).chain([127]).collect();
    for seed in 0..24 {
        let mut rng = Seeded::from_seed(seed);
        let byte = *controls
            .get(rng.index(controls.len())?)
            .ok_or("a control byte")?;
        let name = format!("a{}b", char::from(byte));
        let (_root, state, tree, tmp) = layout("control", &name)?;
        match confined(Platform::Macos, &state, &tree, &tmp) {
            Err(ConfineError::Invalid(source)) => {
                assert_eq!(source.kind(), io::ErrorKind::InvalidInput, "seed {seed}");
            }
            unexpected => return Err(format!("seed {seed} byte {byte}: {unexpected:?}").into()),
        }
    }
    let (_root, state, tree, tmp) = layout("newline", "a\nb")?;
    assert!(
        matches!(
            confined(Platform::Linux, &state, &tree, &tmp),
            Err(ConfineError::Invalid(_))
        ),
        "a rule path holds no newline"
    );
    Ok(())
}

/// The detail of a probe refusal.
fn probe_detail(confine: &Confine) -> Result<String, SimError> {
    match confine.probe(&path_env()?) {
        Err(ConfineError::Probe { detail }) => Ok(detail),
        Err(other) => Err(SimError::Exec(ExecError::Confine(other))),
        Ok(()) => Err(SimError::Missing("a probe refusal")),
    }
}

/// A directory planted at either probe name before the probe runs leaves a file the
/// probe cannot remove: the session is refused, never judged confined on it.
#[test]
fn sim_confine_a_planted_probe_name_refuses_the_session() -> TestResult {
    for planted in ["../probe-outside", "probe-inside"] {
        let (_root, state, tree, tmp) = layout("planted", "w")?;
        let confine = confined(Platform::host(), &state, &tree, &tmp)?;
        let at = tmp.join(planted);
        std::fs::create_dir(&at)?;
        let detail = probe_detail(&confine)?;
        assert!(
            detail.starts_with("the probe's files could not be removed: "),
            "{planted}: {detail}"
        );
        assert!(at.is_dir(), "{planted}: what was planted is left alone");
        std::fs::remove_dir(&at)?;
        confine.probe(&path_env()?)?;
    }
    Ok(())
}

/// A scratch directory that takes no write (a read-only mount, a full quota) is
/// refused by what the probe saw, before any command runs in it.
#[test]
fn sim_confine_a_scratch_that_takes_no_write_refuses_the_session() -> TestResult {
    let (_root, state, tree, tmp) = layout("readonly", "w")?;
    let confine = confined(Platform::host(), &state, &tree, &tmp)?;
    let detail = under_mode(&tmp, 0o555, || probe_detail(&confine))??;
    assert_eq!(detail, "a write inside the workspace was refused");
    assert!(
        !tmp.with_file_name("probe-outside").exists(),
        "nothing beside"
    );
    // A scratch directory with no parent leaves nowhere to prove a refusal against.
    let rootless = Confine {
        tree,
        scratch: PathBuf::from("/"),
        prefix: Vec::new(),
    };
    assert_eq!(
        probe_detail(&rootless)?,
        "the workspace has no parent directory"
    );
    Ok(())
}

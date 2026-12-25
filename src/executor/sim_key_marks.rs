//! The journal key marks a start leaves (larry#913): a start of the executor
//! keeps its key file inside its own tree and never writes under the operator's
//! home, and the adoption mark of a state directory that is gone is pruned.
//!
//! Source: MEASURED 2026-12-04 (larry#913): the real `~/.config/larry` held
//! 95,720 entries on the Mac and 33,448 on Oracle, nearly all
//! `journal.key.adopted.<blake3 of a state dir>` marks of state directories the
//! test suite has since removed. The oracle is the directory listing itself and
//! who wrote each file, never the code's own answer.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lgwks_std::hash::blake3;

use super::super::Settings;
use super::super::sim_tree;
use super::super::sim_tree::path_env;
use super::HostKey;
use crate::sim_error::SimError;

/// What every simulation here returns.
type TestResult = Result<(), SimError>;

/// The most dead marks one start's prune may take (larry#913): the sim pins the
/// bound the product scans with, so a changed bound fails here first.
const PRUNE_BOUND: usize = 1024;

/// The product prunes with exactly the bound this file pins: a different bound
/// is a changed rule, and fails here first.
#[test]
fn the_prune_scans_exactly_the_bound_the_sim_pins() {
    assert_eq!(super::MAX_PRUNE_MARKS, PRUNE_BOUND);
}

/// The scratch a start's state tree lives in removes the key tree beside it
/// when it drops: no test tree, however it ends, leaves a key or a mark behind
/// (larry#913).
#[test]
fn sim_a_scratch_removes_the_key_tree_beside_it_when_it_drops() -> TestResult {
    let state = sim_tree::scratch("key-marks-sidecar")?;
    let key = sim_tree::key_file(&state)?;
    assert!(key.try_exists()?, "the start's key file is beside its tree");
    let sidecar = key
        .parent()
        .map(Path::to_path_buf)
        .ok_or(SimError::Missing("the key file has no directory"))?;
    drop(state);
    assert!(
        !sidecar.try_exists()?,
        "the key tree beside a removed state tree is removed"
    );
    Ok(())
}

/// A [`super::KeyFault`] as the simulations' own error.
fn keyed<T>(result: Result<T, super::KeyFault>) -> Result<T, SimError> {
    result.map_err(|fault| SimError::Io(io::Error::other(fault.to_string())))
}

/// The host key held in `file`, made there when it is not yet, for the state
/// directory `state`.
fn filed(file: &Path, state: &Path) -> Result<HostKey, SimError> {
    let read = |name: &str| (name == "LARRY_JOURNAL_KEY_FILE").then(|| file.display().to_string());
    keyed(HostKey::from_env(&read, state))
}

/// A key file's directory with a gone and a kept state tree, each adopted by
/// the host key: the shape every prune sim starts from (larry#913).
fn adopted_pair(
    label: &str,
) -> Result<
    (
        sim_tree::Scratch,
        PathBuf,
        sim_tree::Scratch,
        sim_tree::Scratch,
    ),
    SimError,
> {
    let keys = sim_tree::scratch(label)?;
    let file = keys.join("journal.key");
    let gone = sim_tree::scratch(&format!("{label}-gone"))?;
    let kept = sim_tree::scratch(&format!("{label}-kept"))?;
    let host = filed(&file, &kept)?;
    keyed(keyed(host.for_start(&gone))?.end_adoption())?;
    keyed(keyed(host.for_start(&kept))?.end_adoption())?;
    Ok((keys, file, gone, kept))
}

/// The name of `state`'s adoption mark beside the key file `file`, as the
/// adoption protocol spells it: the key file's own name, `.adopted.`, then the
/// hex BLAKE3 of the state path (ADR 0193).
fn mark_name(file: &Path, state: &Path) -> Result<String, SimError> {
    let own = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(SimError::Missing("the key file has no name"))?;
    Ok(format!(
        "{own}.adopted.{}",
        lgwks_std::hex::encode(blake3(state.as_os_str().as_encoded_bytes()).as_bytes())
    ))
}

/// The adopted-mark names beside the key file `file`, sorted.
fn marks_of(file: &Path) -> io::Result<Vec<String>> {
    let directory = file
        .parent()
        .ok_or_else(|| io::Error::other("the key file has no directory"))?;
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.contains(".adopted.") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Settings over `state` that name `file` as the host key file: the shape every
/// start of this file's simulations runs under.
fn settings_over(state: &Path, file: &Path) -> Result<Settings, SimError> {
    let (state, path, key) = (
        state.to_string_lossy().into_owned(),
        path_env()?,
        file.display().to_string(),
    );
    Ok(Settings::from_env(move |name| match name {
        "LARRY_STATE_DIR" => Some(state.clone()),
        "PATH" => Some(path.clone()),
        "LARRY_JOURNAL_KEY_FILE" => Some(key.clone()),
        _ => None,
    })?)
}

/// A first start whose support names no key file of its own falls back to the
/// operator's home, so the entries under the real `~/.config/larry` grow by one
/// mark every run (larry#913). The start the shared support builds must leave
/// that listing exactly as it found it.
#[test]
fn sim_a_first_start_leaves_no_entry_in_the_operators_home() -> TestResult {
    let state = sim_tree::scratch("key-marks-home")?;
    let home = std::env::home_dir().ok_or(SimError::Missing("the operator's home"))?;
    let larry = home.join(".config").join("larry");
    let before = entries_of(&larry)?;
    let settings = sim_tree::settings(&state, None)?;
    super::super::prepare(&settings)?;
    let after = entries_of(&larry)?;
    assert_eq!(
        before,
        after,
        "a first start of the executor wrote under the operator's home at {}",
        larry.display()
    );
    Ok(())
}

/// How many names `directory` holds; a directory that is not there holds none.
fn entries_of(directory: &Path) -> io::Result<usize> {
    match fs::read_dir(directory) {
        Ok(entries) => Ok(entries.count()),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(cause) => Err(cause),
    }
}

/// A mark whose state directory is gone is housekeeping, not evidence: the next
/// start prunes it and keeps the mark of a directory that still stands
/// (larry#913).
#[test]
fn sim_a_mark_whose_state_directory_is_gone_is_pruned_at_the_next_start() -> TestResult {
    let (_keys, file, gone, kept) = adopted_pair("key-marks-prune")?;
    let gone_mark = mark_name(&file, &gone)?;
    let kept_mark = mark_name(&file, &kept)?;
    drop(gone);
    super::super::prepare(&settings_over(&kept, &file)?)?;
    let marks = marks_of(&file)?;
    assert!(
        !marks.contains(&gone_mark),
        "the mark of the removed state directory was kept: {marks:?}"
    );
    assert!(
        marks.contains(&kept_mark),
        "the mark of the live state directory was pruned: {marks:?}"
    );
    Ok(())
}

/// The prune is bounded: one start reads at most the bound of marks, in name
/// order, and takes the dead ones among them, so however crowded a key
/// directory grew, a start's cost stays bounded; the next start takes the rest
/// (larry#913). The oracle is the sorted name list itself, with the live
/// state's own mark among them.
#[test]
fn sim_the_prune_takes_at_most_its_bound_of_marks_a_start() -> TestResult {
    let keys = sim_tree::scratch("key-marks-bound")?;
    let file = keys.join("journal.key");
    let first = sim_tree::scratch("key-marks-bound-first")?;
    let host = filed(&file, &first)?;
    let mut marks = vec![mark_name(&file, &first)?];
    let mut trees = vec![first];
    for _ in 0..PRUNE_BOUND.saturating_sub(1).saturating_add(2) {
        let dead = sim_tree::scratch("key-marks-bound-more")?;
        marks.push(mark_name(&file, &dead)?);
        trees.push(dead);
    }
    for tree in &trees {
        keyed(keyed(host.for_start(tree))?.end_adoption())?;
    }
    drop(trees);
    let live = sim_tree::scratch("key-marks-bound-live")?;
    let mut all = marks.clone();
    all.push(mark_name(&file, &live)?);
    all.sort_unstable();
    let scanned_dead = all
        .iter()
        .take(PRUNE_BOUND)
        .filter(|name| marks.contains(name))
        .count();
    let want = marks.len().saturating_sub(scanned_dead);
    super::super::prepare(&settings_over(&live, &file)?)?;
    let mut remaining = marks_of(&file)?;
    let mut dead = dead_marks(&remaining, &marks);
    assert_eq!(
        dead.len(),
        want,
        "one start prunes the dead marks of the marks it scanned, no more: {remaining:?}"
    );
    super::super::prepare(&settings_over(&live, &file)?)?;
    remaining = marks_of(&file)?;
    dead = dead_marks(&remaining, &marks);
    assert!(
        dead.is_empty(),
        "the next start prunes the rest: {remaining:?}"
    );
    Ok(())
}

/// The names of `marks` still beside the key file that are among the dead
/// `recorded` marks.
fn dead_marks<'a>(remaining: &'a [String], recorded: &[String]) -> Vec<&'a String> {
    remaining
        .iter()
        .filter(|name| recorded.contains(name))
        .collect()
}

/// A mark that names no state directory (one an older binary wrote, empty) is
/// never pruned: the prune keeps what it cannot map, and the operator clears it
/// (larry#913).
#[test]
fn sim_a_mark_that_names_no_state_directory_is_kept() -> TestResult {
    let keys = sim_tree::scratch("key-marks-legacy")?;
    let file = keys.join("journal.key");
    let gone = PathBuf::from("/larry-key-marks-a-state-directory-long-gone");
    let legacy = keys.join(mark_name(&file, &gone)?);
    fs::write(&legacy, b"")?;
    let live = sim_tree::scratch("key-marks-legacy-live")?;
    super::super::prepare(&settings_over(&live, &file)?)?;
    assert!(
        legacy.try_exists()?,
        "a mark that names no state directory is kept"
    );
    Ok(())
}

/// A mark whose content names another directory than the one its name digests
/// is kept: the key directory is the adoption proof (ADR 0193), so an edited
/// mark pointing at a gone path must never unseal a live directory's journals
/// (larry#913; CWE-367, a check on data the checker does not own).
#[test]
fn sim_a_mark_whose_content_is_not_its_own_directory_is_kept() -> TestResult {
    let (_keys, file, gone, kept) = adopted_pair("key-marks-forged")?;
    let forged = file.with_file_name(mark_name(&file, &kept)?);
    fs::write(&forged, gone.as_os_str().as_encoded_bytes())?;
    drop(gone);
    super::super::prepare(&settings_over(&kept, &file)?)?;
    assert!(
        forged.try_exists()?,
        "a live directory's mark that names a gone path was pruned"
    );
    Ok(())
}

/// A dead mark that sorts after a mark whose content is not its own directory
/// is still pruned: the prune keeps the mismatched mark and goes on, so one
/// edited mark never ends the sweep early (larry#913). The mismatched mark has
/// the fixed name the legacy sim uses, and the test finds a dead state whose
/// mark sorts after it.
#[test]
fn sim_a_dead_mark_after_a_mismatched_mark_is_still_pruned() -> TestResult {
    let keys = sim_tree::scratch("key-marks-mismatch")?;
    let file = keys.join("journal.key");
    let named = mark_name(&file, &PathBuf::from("/larry-key-marks-never-a-directory"))?;
    let mismatched = keys.join(&named);
    let elsewhere = sim_tree::scratch("key-marks-mismatch-elsewhere")?;
    fs::write(&mismatched, elsewhere.as_os_str().as_encoded_bytes())?;
    let mut found = None;
    for index in 0..64_u32 {
        let tree = sim_tree::scratch(&format!("key-marks-mismatch-dead-{index}"))?;
        let name = mark_name(&file, &tree)?;
        if name > named {
            found = Some((tree, name));
            break;
        }
    }
    let (dead, dead_mark) = found.ok_or(SimError::Missing(
        "no dead mark sorts after the mismatched mark",
    ))?;
    let host = filed(&file, &dead)?;
    keyed(keyed(host.for_start(&dead))?.end_adoption())?;
    drop((elsewhere, dead));
    let live = sim_tree::scratch("key-marks-mismatch-live")?;
    super::super::prepare(&settings_over(&live, &file)?)?;
    assert!(
        mismatched.try_exists()?,
        "a mark whose content is not its own directory is kept"
    );
    assert!(
        !keys.join(&dead_mark).try_exists()?,
        "a dead mark past a mismatched mark is pruned"
    );
    Ok(())
}

/// A dead mark that sorts after a legacy mark is still pruned: the prune
/// skips a mark it cannot map and takes the rest, in name order, so one
/// unreadable mark never ends the sweep early (larry#913). The mark names are
/// hashes, so the test finds a dead state whose mark sorts after the legacy
/// mark's whatever the scratch counter holds.
#[test]
fn sim_a_dead_mark_after_a_legacy_mark_is_still_pruned() -> TestResult {
    let keys = sim_tree::scratch("key-marks-order")?;
    let file = keys.join("journal.key");
    let legacy_name = mark_name(&file, &PathBuf::from("/larry-key-marks-never-a-directory"))?;
    let legacy = keys.join(&legacy_name);
    fs::write(&legacy, b"")?;
    let mut found = None;
    for index in 0..64_u32 {
        let tree = sim_tree::scratch(&format!("key-marks-order-dead-{index}"))?;
        let name = mark_name(&file, &tree)?;
        if name > legacy_name {
            found = Some((tree, name));
            break;
        }
    }
    let (dead, gone_mark) = found.ok_or(SimError::Missing(
        "no dead mark sorts after the legacy mark",
    ))?;
    let host = filed(&file, &dead)?;
    keyed(keyed(host.for_start(&dead))?.end_adoption())?;
    drop(dead);
    let live = sim_tree::scratch("key-marks-order-live")?;
    super::super::prepare(&settings_over(&live, &file)?)?;
    assert!(
        !keys.join(&gone_mark).try_exists()?,
        "a dead mark past a legacy mark is pruned"
    );
    assert!(
        legacy.try_exists()?,
        "the legacy mark the sweep passed is kept"
    );
    Ok(())
}

/// A file beside the key file that only looks like a mark is left alone: an
/// adoption mark is the key file's name, `.adopted.`, then 64 hex digits, and
/// anything shorter names no state directory (larry#913). The decoy below
/// carries a gone directory's path, so only the name check can save it.
#[test]
fn sim_a_file_named_almost_like_a_mark_is_left_alone() -> TestResult {
    let keys = sim_tree::scratch("key-marks-decoy")?;
    let file = keys.join("journal.key");
    let live = sim_tree::scratch("key-marks-decoy-live")?;
    let host = filed(&file, &live)?;
    keyed(keyed(host.for_start(&live))?.end_adoption())?;
    let own = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(SimError::Missing("the key file has no name"))?;
    let decoy = keys.join(format!("{own}.adopted.{}", "0".repeat(63)));
    fs::write(&decoy, b"/larry-key-marks-a-state-directory-long-gone")?;
    let probe = sim_tree::scratch("key-marks-decoy-probe")?;
    super::super::prepare(&settings_over(&probe, &file)?)?;
    assert!(
        decoy.try_exists()?,
        "a file that only looks like a mark is kept"
    );
    assert!(file.try_exists()?, "the key file itself is never pruned");
    Ok(())
}

/// A mark that vanished between the listing and the open is skipped, not
/// refused: two starts prune the same directory at once, and the loser must
/// still settle its own state (larry#913). A dangling link fails the open
/// with the same refusal a raced removal would.
#[test]
fn sim_a_vanished_mark_is_skipped_not_refused() -> TestResult {
    let keys = sim_tree::scratch("key-marks-vanished")?;
    let file = keys.join("journal.key");
    let gone = PathBuf::from("/larry-key-marks-a-state-directory-long-gone");
    let vanished = keys.join(mark_name(&file, &gone)?);
    crate::os_names::symlink("/larry-key-marks-never-a-file", &vanished)?;
    let live = sim_tree::scratch("key-marks-vanished-live")?;
    super::super::prepare(&settings_over(&live, &file)?)?;
    assert!(
        vanished.symlink_metadata().is_ok(),
        "a vanished mark is skipped, never taken"
    );
    Ok(())
}

/// A key directory the start cannot clean fails the start instead of silently
/// growing forever: housekeeping that cannot be verified is an error, never a
/// skipped step (larry#913).
#[cfg(unix)]
#[test]
fn sim_an_unwritable_key_directory_fails_the_start() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let (keys, file, gone, kept) = adopted_pair("key-marks-readonly")?;
    drop(gone);
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o555))?;
    let refused = super::super::prepare(&settings_over(&kept, &file)?);
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700))?;
    assert!(
        refused.is_err(),
        "an unwritable key directory fails the start"
    );
    Ok(())
}

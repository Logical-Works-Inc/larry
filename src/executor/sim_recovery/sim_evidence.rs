//! larry#502: the evidence a recovery keeps of a dead run must not outlive its run
//! forever. A host whose keyed runs keep dying must not end with a state directory of
//! one file per dead run: the evidence belongs in the store, under the tenant's quota,
//! and the journals directory holds only a live run's journal and lock.
//!
//! The oracle is the count and the bytes the operating system reports for the state
//! directory, and the rows the store keeps, never this code's own answer.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lgwks_std::seeded::Seeded;

use super::super::evidence::{Draft, EVIDENCE_BATCH_BYTES, EvidenceWindow, adopt_legacy};
use super::super::{JOURNALS_DIR, MAX_RECOVERED, Recovery, journal_path};
use super::keyed::{evidence, recover};
use super::{TestResult, scratch_directory, settings};
use crate::executor::command_limits;
use crate::executor::ledger::Ledger;
use crate::executor::ledger::evidence::{Evidence, KeptRun};
use crate::executor::rlimit::{CommandLimits, Which};
use crate::faults::Faults;

/// The keyed runs this simulation drives: the issue's million, never a smaller sample.
const RUNS: u64 = 1_000_000;

/// The most entries the state directory may hold once every run has ended: the store and
/// its two write-ahead files, the journals directory, and the key a start writes.
const MAX_ENTRIES: usize = 8;

/// The most bytes the store's three files may hold: the tenant's shipped evidence quota of
/// 4,096 MiB is far above this; the evidence of the dead runs of a million keyed runs
/// must fit it.
const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;

/// The store's three files, as the ledger keeps them.
const STORE_FILES: [&str; 3] = ["executor.db", "executor.db-wal", "executor.db-shm"];

/// One day, the unit of the evidence window.
const DAY: Duration = Duration::from_secs(86_400);

/// When every row these simulations keep is recorded, since the epoch.
const START: Duration = Duration::from_secs(1_900_000_000);

/// The environment `larry limits` reads for `tenant` on `state`.
fn environment<'a>(state: &'a Path, tenant: &'a str) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| match name {
        "LARRY_STATE_DIR" => Some(state.display().to_string()),
        "LARRY_TENANT" => Some(tenant.to_owned()),
        _ => None,
    }
}

/// Applies `words` to `tenant`'s limits row, and answers the tenant key the store files its
/// rows under with that row.
fn limited(
    state: &Path,
    tenant: &str,
    words: &[&str],
) -> Result<(String, CommandLimits), Box<dyn std::error::Error>> {
    let read = environment(state, tenant);
    command_limits(&read, words)?;
    let ledger = Ledger::open(state)?;
    let (_, key) = ledger.selected_tenant(state, &read)?;
    let limits = ledger.command_limits(&key)?;
    Ok((key, limits))
}

/// Records `runs` as `tenant`'s evidence at `at`.
fn keep(
    ledger: &Ledger,
    tenant: &str,
    runs: &[(&str, Evidence, &[u8])],
    at: Duration,
) -> TestResult {
    let rows: Vec<KeptRun<'_>> = runs
        .iter()
        .map(|entry| KeptRun {
            task_id: entry.0,
            tenant,
            evidence: entry.1,
            journal: entry.2,
        })
        .collect();
    ledger.keep_evidence(&rows, at)?;
    Ok(())
}

/// One entry of a directory.
fn entries(path: &Path) -> Result<usize, std::io::Error> {
    std::fs::read_dir(path).map(|read| read.count())
}

/// The bytes of the store's three files under `state`.
fn store_bytes(state: &Path) -> Result<u64, std::io::Error> {
    let mut total = 0_u64;
    for name in STORE_FILES {
        match std::fs::metadata(state.join(name)) {
            Ok(meta) => total = total.saturating_add(meta.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

/// A million keyed runs, of which a seeded share were killed with a journal the store
/// recovers or refuses: the journals directory holds no evidence file after them, the
/// state directory's entry count and the store's bytes stay under the named bounds, and
/// the newest dead run is still answered from the store (larry#502).
///
/// A run that returned leaves nothing: the gate removes its journal before it returns, so
/// its run is one id of the million and no file. A killed run's journal is the empty file a
/// run that has appended nothing leaves, and the start's sweep opens it under the host key,
/// restores and ticks it, and writes the evidence the store keeps.
#[test]
fn sim_one_million_keyed_runs_keep_db_and_state_dir_bounded() -> TestResult {
    let (scopes, _capacity) = settings()?;
    let state = scratch_directory()?;
    let mut seeded = Seeded::from_seed(0x5EED_0000_0000_0050);
    let (mut recovered, mut refused, mut finished) = (0_u64, 0_u64, 0_u64);
    let mut window = 0_usize;
    let mut newest_dead = String::new();
    for index in 0..RUNS {
        let id = format!("018f0000-0000-7000-8006-{index:012x}");
        // One run in 128 dies with its journal left behind: enough dead runs to
        // pile thousands of evidence files on the code before, few enough that
        // the sweep proving them gone fits the mutation gate's budget (larry#502).
        if seeded.below(128)? != 0 {
            // A run that returned: its journal is made and removed with it, so no file is left.
            finished = finished.saturating_add(1);
            continue;
        }
        // A killed run: its journal is sound, or holds bytes this store refuses.
        let path = journal_path(&state, &id);
        if seeded.below(2)? == 0 {
            std::fs::File::create(&path)?;
            recovered = recovered.saturating_add(1);
        } else {
            std::fs::write(&path, format!("garbage-{index}").as_bytes())?;
            refused = refused.saturating_add(1);
        }
        newest_dead.clone_from(&id);
        window = window.saturating_add(1);
        if window == MAX_RECOVERED {
            recover(&state, &scopes)?;
            window = 0;
        }
    }
    if window > 0 {
        recover(&state, &scopes)?;
    }
    assert_eq!(
        recovered.saturating_add(refused).saturating_add(finished),
        RUNS,
        "every run of the million is one of the three"
    );
    let journals = entries(&state.join(JOURNALS_DIR))?;
    let store = store_bytes(&state)?;
    let directory = entries(&state)?;
    assert!(
        journals <= MAX_ENTRIES,
        "{RUNS} keyed runs ({recovered} recovered, {refused} refused, {finished} finished) \
         left {journals} entries in journals/, over the bound of {MAX_ENTRIES}"
    );
    assert!(
        directory <= MAX_ENTRIES,
        "the state directory holds {directory} entries after {RUNS} runs, over {MAX_ENTRIES}"
    );
    assert!(
        store <= MAX_STORE_BYTES,
        "the store holds {store} bytes after {RUNS} runs, over {MAX_STORE_BYTES}"
    );
    assert!(
        !newest_dead.is_empty() && !journal_path(&state, &newest_dead).exists(),
        "the newest dead run's journal was set aside, not left running"
    );
    assert!(
        evidence(&state, &newest_dead)?.is_some(),
        "the newest dead run is still answered from the store, not evicted"
    );
    Ok(())
}

/// The row quota keeps the newest runs and the day window expires them: a tenant at four
/// rows holds the last four it kept, and one kept past its two-day window is gone with the
/// next write (larry#502).
#[test]
fn sim_the_evidence_rows_expire_with_the_tenants_window() -> TestResult {
    let state = scratch_directory()?;
    let (tenant, limits) = limited(&state, "ada", &["evidence_rows=4", "evidence_days=2"])?;
    assert_eq!(
        limits.get(Which::EvidenceRows),
        4,
        "the row the operator set"
    );
    let ledger = Ledger::open(&state)?;
    let mut kept = Vec::new();
    for index in 0..6_u32 {
        let id = format!("run-{index}");
        keep(
            &ledger,
            &tenant,
            &[(&id, Evidence::Recovered, b"journal")],
            START,
        )?;
        kept.push(id);
    }
    for (index, id) in kept.iter().enumerate() {
        let found = ledger.evidence(&tenant, id)?;
        if index < 2 {
            assert_eq!(found, None, "{id} left at the four-row quota");
        } else {
            assert_eq!(found, Some(Evidence::Recovered), "{id} stands");
        }
    }
    // Three days on, every row of the first day is past the two-day window.
    let later = START.saturating_add(DAY.saturating_mul(3));
    keep(
        &ledger,
        &tenant,
        &[("fresh", Evidence::Refused, b"j")],
        later,
    )?;
    for id in &kept {
        assert_eq!(
            ledger.evidence(&tenant, id)?,
            None,
            "{id} expired with its window"
        );
    }
    assert_eq!(
        ledger.evidence(&tenant, "fresh")?,
        Some(Evidence::Refused),
        "the run past the window is the one kept"
    );
    Ok(())
}

/// The byte quota drops the oldest evidence first: a tenant of one MiB holds the second
/// 700 KiB row and not the first, and its tally is the rows' own (larry#502).
#[test]
fn sim_the_evidence_byte_quota_drops_the_oldest_first() -> TestResult {
    let state = scratch_directory()?;
    let (tenant, _limits) = limited(&state, "ada", &["evidence_mib=1", "evidence_rows=100"])?;
    let ledger = Ledger::open(&state)?;
    let large = vec![b'r'; 700 * 1024];
    keep(
        &ledger,
        &tenant,
        &[("first", Evidence::Recovered, &large)],
        START,
    )?;
    keep(
        &ledger,
        &tenant,
        &[("second", Evidence::Recovered, &large)],
        START,
    )?;
    assert_eq!(
        ledger.evidence(&tenant, "first")?,
        None,
        "the older row left for the byte quota"
    );
    assert_eq!(
        ledger.evidence(&tenant, "second")?,
        Some(Evidence::Recovered),
        "the newest row stands"
    );
    let used: (i64, i64) =
        lgwks_deps::storefront::rusqlite::Connection::open(state.join("executor.db"))?.query_row(
            "SELECT held_rows, held_bytes FROM evidence_usage WHERE tenant = ?1",
            [&tenant],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    assert_eq!(
        used,
        (1, 700 * 1024),
        "the tally is the rows the store holds"
    );
    Ok(())
}

/// A row past the byte quota on its own is still kept when it is the newest: the retry that
/// follows the sweep reads a row the store kept, never one it dropped (larry#502).
#[test]
fn sim_an_over_quota_evidence_row_is_still_kept_when_newest() -> TestResult {
    let state = scratch_directory()?;
    let (tenant, _limits) = limited(&state, "ada", &["evidence_mib=1", "evidence_rows=100"])?;
    let ledger = Ledger::open(&state)?;
    let large = vec![b'r'; 2 * 1024 * 1024];
    keep(
        &ledger,
        &tenant,
        &[("only", Evidence::Recovered, &large)],
        START,
    )?;
    assert_eq!(
        ledger.evidence(&tenant, "only")?,
        Some(Evidence::Recovered),
        "the newest row stays past the byte quota"
    );
    Ok(())
}

/// One tenant's evidence is nobody else's, and a second tenant's quota pressure never
/// evicts the first tenant's rows (larry#502, CWE-639).
#[test]
fn sim_another_tenant_never_reads_or_evicts_evidence() -> TestResult {
    let state = scratch_directory()?;
    let (ada, _ada_limits) = limited(&state, "ada", &["evidence_rows=1"])?;
    let (bo, _bo_limits) = limited(&state, "bo", &["evidence_rows=1"])?;
    assert_ne!(ada, bo, "two names are two tenants");
    let ledger = Ledger::open(&state)?;
    keep(
        &ledger,
        &ada,
        &[("ada-run", Evidence::Recovered, b"a")],
        START,
    )?;
    keep(
        &ledger,
        &bo,
        &[("bo-run", Evidence::Recovered, b"b")],
        START,
    )?;
    keep(&ledger, &bo, &[("bo-next", Evidence::Refused, b"c")], START)?;
    assert_eq!(
        ledger.evidence(&ada, "ada-run")?,
        Some(Evidence::Recovered),
        "the first tenant's row stays under the second's quota pressure"
    );
    assert_eq!(
        ledger.evidence(&bo, "bo-run")?,
        None,
        "the second tenant's oldest row left its own quota"
    );
    assert_eq!(
        ledger.evidence(&ada, "bo-next")?,
        None,
        "one tenant never reads another's row"
    );
    assert_eq!(
        ledger.evidence(&bo, "ada-run")?,
        None,
        "nor the other way round"
    );
    Ok(())
}

/// The first evidence of a run stands for every later recovery of it, its bytes included:
/// a second sweep of the same id writes no second row (larry#502).
#[test]
fn sim_the_first_evidence_of_a_run_stands_for_every_later_recovery() -> TestResult {
    let state = scratch_directory()?;
    let (tenant, _limits) = limited(&state, "ada", &[])?;
    let ledger = Ledger::open(&state)?;
    keep(
        &ledger,
        &tenant,
        &[("run", Evidence::Recovered, b"one")],
        START,
    )?;
    keep(
        &ledger,
        &tenant,
        &[("run", Evidence::Refused, b"two")],
        START,
    )?;
    assert_eq!(
        ledger.evidence(&tenant, "run")?,
        Some(Evidence::Recovered),
        "the first recovery's kind is the run's"
    );
    let journal: Vec<u8> =
        lgwks_deps::storefront::rusqlite::Connection::open(state.join("executor.db"))?.query_row(
            "SELECT journal FROM run_evidence WHERE task_id = ?1",
            ["run"],
            |row| row.get(0),
        )?;
    assert_eq!(journal, b"one", "and the first recovery's bytes are");
    Ok(())
}

/// Each evidence file an earlier build left is read into the store once and removed, so an
/// upgraded host keeps no pile of them; a second start finds nothing to adopt (larry#502).
#[test]
fn sim_each_evidence_file_is_read_into_the_store_once_and_removed() -> TestResult {
    let (scopes, _capacity) = settings()?;
    let state = scratch_directory()?;
    let journals = state.join(JOURNALS_DIR);
    let recovered = journals.join("old-recovered.recovered");
    let refused = journals.join("old-refused.refused");
    std::fs::write(&recovered, b"journal bytes")?;
    std::fs::write(&refused, b"garbage")?;
    let first = recover(&state, &scopes)?;
    assert_eq!(first.set_aside, 0, "an evidence file is no running journal");
    assert!(
        !recovered.exists() && !refused.exists(),
        "each evidence file is removed once the store holds its row"
    );
    assert!(
        evidence(&state, "old-recovered")?.is_some_and(|line| line.contains("recovered")),
        "the recovered file is recovered evidence"
    );
    assert!(
        evidence(&state, "old-refused")?.is_some_and(|line| line.contains("refused")),
        "the refused file is refused evidence"
    );
    let second = recover(&state, &scopes)?;
    assert_eq!(second.set_aside, 0, "a second start recovers nothing");
    assert!(
        !recovered.exists() && !refused.exists(),
        "and makes no evidence file again"
    );
    Ok(())
}

/// One draft for the window tests: `journal` bytes, at a path no start reads unless `path` is
/// the file the test made.
fn draft(task: &str, journal: Vec<u8>, path: PathBuf) -> Draft {
    Draft {
        task_id: task.to_owned(),
        tenant: String::new(),
        evidence: Evidence::Recovered,
        journal,
        path,
        lock: None,
    }
}

/// The window is full exactly at its byte bound, not one byte before it: a sweep of
/// [`EVIDENCE_BATCH_BYTES`] is written, and a sweep one byte under waits for more (larry#502).
#[test]
fn sim_the_evidence_window_is_full_exactly_at_its_byte_bound() {
    let mut window = EvidenceWindow::default();
    let absent = PathBuf::from("/nonexistent/journal");
    assert!(
        !window.hold(draft(
            "a",
            vec![0; EVIDENCE_BATCH_BYTES - 1],
            absent.clone()
        )),
        "one byte under the bound is not full"
    );
    assert!(
        window.hold(draft("b", vec![0; 1], absent)),
        "exactly the bound is full"
    );
}

/// A journal already gone when its window flushes is the same settled outcome as a removal:
/// the row stands and it counts as set aside, rather than failing the whole sweep (larry#502).
#[test]
fn sim_a_flushed_window_sets_aside_a_gone_journal_and_keeps_its_evidence() -> TestResult {
    let state = scratch_directory()?;
    let ledger = Ledger::open(&state)?;
    let mut window = EvidenceWindow::default();
    let gone = state.join(JOURNALS_DIR).join("gone.journal");
    window.hold(draft("gone", b"journal".to_vec(), gone));
    let mut recovery = Recovery::default();
    window.flush(&ledger, &mut recovery)?;
    assert_eq!(
        recovery.set_aside, 1,
        "a journal already gone is set aside, not failed"
    );
    assert!(
        evidence(&state, "gone")?.is_some(),
        "its evidence row is the store's"
    );
    Ok(())
}

/// Adopting a state directory's old evidence skips a file that is no evidence at all and goes
/// on to the next, so one stray name never drops the pile behind it (larry#502).
#[test]
fn sim_adopting_skips_a_file_that_is_no_evidence_and_takes_the_next() -> TestResult {
    let state = scratch_directory()?;
    let journals = state.join(JOURNALS_DIR);
    let stray = journals.join("noise.journal");
    let kept = journals.join("old.recovered");
    std::fs::write(&stray, b"not evidence")?;
    std::fs::write(&kept, b"journal")?;
    let faults = Faults::operator(Some(&*state));
    let ledger = Ledger::open(&state)?;
    adopt_legacy(
        &ledger,
        &faults,
        &state,
        vec![stray.clone(), kept.clone()],
        4096,
    )?;
    assert!(stray.exists(), "a file that is no evidence is left alone");
    assert!(
        !kept.exists(),
        "the evidence after it is adopted and removed"
    );
    assert!(
        evidence(&state, "old")?.is_some(),
        "and its row is the store's"
    );
    Ok(())
}

/// An evidence file the start cannot remove stays for the next start and is a typed journals
/// error, never counted as removed because the failure was not `NotFound` (larry#502).
#[cfg(unix)]
#[test]
fn sim_an_evidence_file_that_cannot_be_removed_stays_for_the_next_start() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let state = scratch_directory()?;
    let journals = state.join(JOURNALS_DIR);
    let kept = journals.join("old.recovered");
    std::fs::write(&kept, b"journal")?;
    let faults = Faults::operator(Some(&*state));
    let ledger = Ledger::open(&state)?;
    std::fs::set_permissions(&journals, std::fs::Permissions::from_mode(0o500))?;
    let adopted = adopt_legacy(&ledger, &faults, &state, vec![kept.clone()], 4096);
    std::fs::set_permissions(&journals, std::fs::Permissions::from_mode(0o700))?;
    assert!(
        adopted.is_err(),
        "a removal that fails is a typed journals error"
    );
    assert!(kept.exists(), "and the file stays for the next start");
    Ok(())
}

/// Adopting the same evidence path twice removes it once and reads the second, already-gone removal
/// as the same settled outcome. A removal whose kind is not `NotFound` is a failure, so two paths to
/// one file leave the start clean rather than failing on the second (larry#502).
#[test]
fn sim_adopting_one_file_twice_tolerates_the_second_removal() -> TestResult {
    let state = scratch_directory()?;
    let kept = state.join(JOURNALS_DIR).join("twice.recovered");
    std::fs::write(&kept, b"journal")?;
    let ledger = Ledger::open(&state)?;
    let faults = Faults::operator(Some(&*state));
    adopt_legacy(
        &ledger,
        &faults,
        &state,
        vec![kept.clone(), kept.clone()],
        4096,
    )?;
    assert!(!kept.exists(), "the evidence file is removed once");
    assert!(
        evidence(&state, "twice")?.is_some(),
        "and its row is the store's"
    );
    Ok(())
}

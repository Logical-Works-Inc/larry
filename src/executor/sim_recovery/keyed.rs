//! The recovery sims' side of the keyed journal (larry#487): the host key they
//! tag under, a journal a killed run left behind, and the refusal of a leftover
//! journal this host did not tag as that task's.
//!
//! Source: CWE-345 (insufficient verification of data authenticity). The oracle
//! is who wrote each file and under which name, never the code's own answer.

use std::collections::BTreeSet;
use std::path::Path;

use crate::contracts::authority::{BudgetUnit, Scope};
use crate::contracts::command::{Command, CommandContent, CommandKind};
use crate::contracts::effect::ReconciliationStrategy;
use crate::contracts::error::OrderingError;
use crate::contracts::ids::{RunId, TenantId};
use crate::runtime::error::RuntimeError;
use crate::runtime::payload::WorkProposal;
use crate::runtime::projection::FoldProjection;
use crate::runtime::protocol::{ProtocolCapability, ProtocolOffer};
use crate::runtime::restore;
use lgwks_bot::kernel::journal::RecordJournal;
use lgwks_std::seeded::Seeded;

use super::super::super::gate::{lease_start, task_settings, with_expiry};
use super::super::super::identity;
use super::super::super::journal_key::HostKey;
use super::super::super::{ExecError, Task};
use super::super::{Recovered, Recovery, journal_path, stands};
use super::{SEEDS, TestResult, scratch_directory, settings};
use crate::admitted::admitted;
use crate::faults::Faults;

/// The host key these simulations tag their journals under.
pub(super) const HOST: HostKey = HostKey::new([9; 32]);

/// [`super::super::recover`] on the operator's channel of `state`, with the ledger of `state`.
pub(super) fn recover(state: &Path, policy: &BTreeSet<Scope>) -> Result<Recovery, ExecError> {
    let ledger = super::super::super::ledger::Ledger::open(state)?;
    super::super::recover(
        &Faults::operator(Some(state)),
        state,
        policy,
        &HOST,
        &ledger,
    )
}

/// Why a simulation could not leave a journal behind.
#[derive(Debug, lgwks_macros::Error)]
pub(super) enum LeftError {
    /// The executor refused its settings or its lease.
    #[error("executor: {0}")]
    Exec(#[from] ExecError),
    /// The runtime refused the clock, the journal or the command.
    #[error("runtime: {0}")]
    Runtime(#[from] RuntimeError),
    /// The proposal did not encode.
    #[error("payload: {0}")]
    Encode(#[from] lgwks_std::json::Error),
    /// The command was not one the contracts build.
    #[error("command: {0}")]
    Command(#[from] OrderingError),
}

/// Admits `id`'s command into its durable journal under `scopes` and stops there, as a run killed
/// right after the acknowledgement leaves it. The command is submitted without a display, so its
/// reduce reaches the owner recovery hands it. Returns the run the command names.
pub(super) fn admitted_but_never_ticked(
    state: &Path,
    scopes: &BTreeSet<Scope>,
    id: &str,
) -> Result<RunId, LeftError> {
    let tenant = admitted(TenantId::from_bytes, [9; 16]);
    let holder = identity::worker_of(&tenant)?;
    let (run_id, operation, command_id) = identity::ids_of(id)?;
    let clock = crate::runtime::live_clock()?;
    let run_settings = with_expiry(task_settings(scopes), lease_start(&clock)?)?;
    let proposal = WorkProposal::new(
        run_id,
        tenant,
        operation,
        scopes.clone(),
        1,
        BudgetUnit::Requests,
        ReconciliationStrategy::RequiresHuman,
    );
    let payload = lgwks_std::json::to_vec(&proposal)?;
    let command = Command::new(
        command_id,
        tenant,
        Vec::new(),
        CommandContent::new(CommandKind::Submit, payload.into_boxed_slice()),
    )?;
    let journal = HOST.open(&journal_path(state, id), run_settings.journal_capacity)?;
    let mut runtime = restore::<FoldProjection, _>(run_settings, Recovered, clock, journal)?;
    let principal = runtime
        .principal_issuer()
        .map_err(RuntimeError::from)?
        .authenticate(tenant, holder);
    let offer = ProtocolOffer::new(
        tenant,
        runtime.settings().protocol_range(),
        BTreeSet::from([ProtocolCapability::SubmitCommand]),
        true,
        false,
    )
    .authenticated(principal);
    runtime.submit_protocol(&offer, command, None)?;
    Ok(run_id)
}

/// Rewrites the journal at `path` as the build before the key left it: each entry alone,
/// with no version byte ahead of it and no tag behind it.
fn unkey(path: &Path) -> TestResult {
    let mut entries: Vec<Vec<u8>> = Vec::new();
    for item in RecordJournal::<Vec<u8>>::open(path)?.replay()? {
        let record = item?.record().clone();
        let entry = record
            .get(1..record.len().saturating_sub(32))
            .ok_or("the record is shorter than its tag")?;
        entries.push(entry.to_vec());
    }
    std::fs::remove_file(path)?;
    let mut store = RecordJournal::<Vec<u8>>::open(path)?;
    let tail = store.tail();
    store.compare_and_append_all(tail, &entries)?;
    Ok(())
}

/// The host key held in `file`, made there when it is not yet, for the state directory `state`.
fn filed(file: &Path, state: &Path) -> Result<HostKey, super::super::super::KeyFault> {
    let read = |name: &str| (name == "LARRY_JOURNAL_KEY_FILE").then(|| file.display().to_string());
    HostKey::from_env(&read, state)
}

/// larry#487: a journal written before records were keyed is recovered by the first start that
/// settles its state directory whole, and refused by every later one, so a writer of that
/// directory cannot pass an unkeyed history off as an old one. Each state directory has its own
/// first start. A mark that cannot be asked for or made refuses. Source: CWE-354.
#[test]
fn sim_a_journal_from_before_the_key_is_adopted_until_one_start_settles_the_state() -> TestResult {
    let (scopes, _capacity) = settings()?;
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let old = format!("018f0000-0000-7000-8002-{:012x}", rng.below(1 << 40)?);
        let planted = format!("018f0000-0000-7000-8003-{:012x}", rng.below(1 << 40)?);
        let (state, other, keys) = (
            scratch_directory()?,
            scratch_directory()?,
            scratch_directory()?,
        );
        let file = keys.join("held/journal.key");
        let host = filed(&file, &state)?;
        for (directory, id, ends_as) in [
            (&state, &old, "recovered"),
            (&state, &planted, "refused"),
            (&other, &old, "recovered"),
        ] {
            admitted_but_never_ticked(directory, &scopes, id)?;
            unkey(&journal_path(directory, id))?;
            let start = host.for_start(directory)?;
            let faults = Faults::operator(Some(directory));
            let ledger = super::super::super::ledger::Ledger::open(directory)?;
            let swept = super::super::recover(&faults, directory, &scopes, &start, &ledger)?;
            assert!(swept.kept.is_empty(), "seed {seed:#x}: nothing is kept");
            assert!(
                journal_path(directory, id).with_extension(ends_as).exists(),
                "seed {seed:#x}: the unkeyed journal {id} ends {ends_as}"
            );
            start.end_adoption()?;
            start.end_adoption()?;
        }

        // Two starts that both saw no mark both end the adoption.
        let late = scratch_directory()?;
        let (first, second) = (host.for_start(&late)?, host.for_start(&late)?);
        first.end_adoption()?;
        second.end_adoption()?;

        // The key's directory gone under a start: the mark cannot be made, and says so.
        let unmarked = scratch_directory()?;
        let start = host.for_start(&unmarked)?;
        std::fs::remove_dir_all(keys.join("held"))?;
        let unmade = start.end_adoption();
        assert!(
            matches!(unmade, Err(super::super::super::KeyFault::Io { .. })),
            "seed {seed:#x}: {unmade:?}"
        );

        // A key file name so long that its mark cannot be named cannot be asked for either.
        let long = filed(&keys.join("k".repeat(200)), &state)?;
        let unasked = long.for_start(&state);
        assert!(
            matches!(unasked, Err(super::super::super::KeyFault::Io { .. })),
            "seed {seed:#x}: {unasked:?}"
        );
    }
    Ok(())
}

/// larry#487: two tenants that send one task under one idempotency key are two runs with two
/// journal keys, so one tenant's journal copied under the other's name is refused. Source:
/// CWE-345.
#[test]
fn sim_two_tenants_keep_separate_journal_keys() -> TestResult {
    let (scopes, _capacity) = settings()?;
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let asked = format!(
            r#"{{"repo":"/tmp/a","base":"HEAD","acceptance":[["true"]],"idempotency_key":"k{:x}"}}"#,
            rng.below(1 << 40)?
        );
        let task = Task::parse(asked.as_bytes())?;
        let first = identity::named_tenant("sim-mine")?;
        let second = identity::named_tenant("sim-theirs")?;
        let mine = identity::run_id(&task, &first, |_| Ok(false))?;
        let theirs = identity::run_id(&task, &second, |_| Ok(false))?;
        assert_ne!(mine, theirs, "seed {seed:#x}: one request, two runs");
        for id in [&mine, &theirs] {
            let version = lgwks_std::id::Uuid::parse(id)?.version();
            assert_eq!(
                version,
                Some(8),
                "seed {seed:#x}: nothing stands, so {id} is new"
            );
        }

        let state = scratch_directory()?;
        admitted_but_never_ticked(&state, &scopes, &mine)?;
        std::fs::copy(journal_path(&state, &mine), journal_path(&state, &theirs))?;
        assert_eq!(
            recover(&state, &scopes)?.set_aside,
            2,
            "seed {seed:#x}: both are set aside"
        );
        assert!(
            journal_path(&state, &mine)
                .with_extension("recovered")
                .exists(),
            "seed {seed:#x}: the tenant's own journal recovers"
        );
        assert!(
            journal_path(&state, &theirs)
                .with_extension("refused")
                .exists(),
            "seed {seed:#x}: the copy under the other tenant's run is refused"
        );
    }
    Ok(())
}

/// larry#497: an id an earlier build used stands exactly while its journal or the evidence
/// kept of it is there, and another run's files never make it stand.
#[test]
fn sim_a_run_id_stands_only_while_its_own_files_are_there() -> TestResult {
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let id = format!("018f0000-0000-7000-8004-{:012x}", rng.below(1 << 40)?);
        let other = format!("018f0000-0000-7000-8005-{:012x}", rng.below(1 << 40)?);
        let state = scratch_directory()?;
        let path = journal_path(&state, &id);
        std::fs::create_dir_all(path.parent().ok_or("a journal has a directory")?)?;
        assert!(!stands(&state, &id)?, "seed {seed:#x}: an empty state");
        for extension in ["journal", "recovered", "refused"] {
            let file = path.with_extension(extension);
            std::fs::write(&file, b"")?;
            assert!(stands(&state, &id)?, "seed {seed:#x}: {extension} stands");
            assert!(
                !stands(&state, &other)?,
                "seed {seed:#x}: {extension} of another run"
            );
            std::fs::remove_file(&file)?;
            assert!(!stands(&state, &id)?, "seed {seed:#x}: {extension} gone");
        }
    }
    Ok(())
}

/// larry#487: a leftover journal this host's key did not tag as this task's is not replayed. One
/// moved under another task's name, and one another host tagged, are each set aside as refused,
/// which a keyed retry reads as evidence rather than as this run's history. Source: CWE-345.
#[test]
fn sim_a_leftover_journal_this_host_did_not_tag_is_set_aside_refused() -> TestResult {
    let (scopes, _capacity) = settings()?;
    for seed in SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let id = format!("018f0000-0000-7000-8000-{:012x}", rng.below(1 << 40)?);
        let moved = format!("018f0000-0000-7000-8001-{:012x}", rng.below(1 << 40)?);
        let state = scratch_directory()?;
        admitted_but_never_ticked(&state, &scopes, &id)?;
        std::fs::rename(journal_path(&state, &id), journal_path(&state, &moved))?;
        assert_eq!(
            recover(&state, &scopes)?.set_aside,
            1,
            "seed {seed:#x}: the moved journal is set aside"
        );
        assert!(
            journal_path(&state, &moved)
                .with_extension("refused")
                .exists(),
            "seed {seed:#x}: another task's records are refused"
        );

        admitted_but_never_ticked(&state, &scopes, &id)?;
        let foreign = HostKey::new([u8::try_from(rng.below(8)?)?; 32]);
        let faults = Faults::operator(Some(&state));
        let ledger = super::super::super::ledger::Ledger::open(&state)?;
        let swept = super::super::recover(&faults, &state, &scopes, &foreign, &ledger)?;
        assert_eq!(swept.set_aside, 1, "seed {seed:#x}: set aside once");
        assert!(
            journal_path(&state, &id).with_extension("refused").exists(),
            "seed {seed:#x}: another host's records are refused"
        );
    }
    Ok(())
}

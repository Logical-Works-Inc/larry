//! A question, its human's approval and the effect they allow restore once their run is retired
//! (larry#486, larry#489).
//!
//! Requirement proved: a full run table retires an answered, sealed run, and what is left restores
//! with each answer judged again. `sim_forged_restore` asks and approves through these helpers,
//! then changes what was written.

use crate::support;

use std::collections::BTreeSet;
use std::time::Duration;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::ids::{CommandId, ContentDigest, TenantId, WorkerId};
use lgwks_larry::contracts::state::RunState;
use lgwks_larry::runtime::journal::Journal;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::protocol::{PrincipalIssuer, ProtocolOffer};
use lgwks_larry::runtime::{Answer, Decision, Question, Subject, restore};

use support::admitted::admitted;
use support::{
    Client, TestRuntime, clock, command_id, epoch, file_read as work, human_as, operation, run,
    seeded, settings, succeeded, tenant,
};

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The journal ceiling every open uses.
pub(crate) const CAPACITY: usize = 256;

/// The tenants that ask.
pub(crate) const TENANTS: [u8; 3] = [1, 2, 3];

/// The answer schema every genuine question names.
pub(crate) const SCHEMA: &[u8] = b"larry486/schema";

pub(crate) fn worker(byte: u8) -> WorkerId {
    admitted(WorkerId::from_bytes, [byte; 16])
}

/// The one worker every question names.
pub(crate) fn respondent() -> WorkerId {
    worker(1)
}

/// A client with a human at it, proved to be [`respondent`] by `issuer`.
fn human(issuer: &PrincipalIssuer, tenant_id: TenantId) -> ProtocolOffer {
    human_as(issuer, tenant_id, respondent())
}

/// The identity of tenant `byte`'s question.
pub(crate) fn asked(byte: u8) -> CommandId {
    command_id(byte.saturating_add(10))
}

/// The identity of tenant `byte`'s answer.
pub(crate) fn answered(byte: u8) -> CommandId {
    command_id(byte.saturating_add(20))
}

/// What tenant `byte`'s question is about, under the answer schema `schema`.
pub(crate) fn subject(byte: u8, schema: &[u8]) -> Outcome<Subject> {
    Ok(Subject::new(
        run(byte),
        operation(byte),
        work(byte)?.content().digest(),
        ContentDigest::over(&[schema]),
    ))
}

pub(crate) fn question(byte: u8, requester: WorkerId) -> Outcome<Question> {
    let expires = epoch()?
        .checked_add(Duration::from_secs(600))
        .ok_or("fixture expiry overflow")?;
    Ok(Question::new(
        subject(byte, SCHEMA)?,
        requester,
        respondent(),
        expires,
        BTreeSet::from([Scope::FileRead]),
    ))
}

pub(crate) fn approve_read() -> Decision {
    Decision::Approve(BTreeSet::from([Scope::FileRead]))
}

/// The tenant of `offer` sends `kind` under `id` through it.
fn send<T: lgwks_std::json::serde::Serialize>(
    runtime: &mut TestRuntime,
    offer: &ProtocolOffer,
    byte: u8,
    id: CommandId,
    kind: CommandKind,
    body: &T,
) -> Outcome {
    let bytes = lgwks_std::json::to_vec(body)?.into_boxed_slice();
    let content = CommandContent::new(kind, bytes);
    let command = Command::new(id, tenant(byte), Vec::new(), content)?;
    runtime.submit_protocol(offer, command, None)?;
    Ok(())
}

/// Tenant `byte` asks about its read and its human, proved by `issuer`, approves it.
pub(crate) fn ask_and_approve(
    runtime: &mut TestRuntime,
    issuer: &PrincipalIssuer,
    byte: u8,
) -> Outcome {
    let offer = human(issuer, tenant(byte));
    let ask = question(byte, worker(0xA0))?;
    send(runtime, &offer, byte, asked(byte), CommandKind::Ask, &ask)?;
    let seen = subject(byte, SCHEMA)?;
    let reply = Answer::new(asked(byte), respondent(), seen, approve_read());
    let (id, kind) = (answered(byte), CommandKind::Answer);
    send(runtime, &offer, byte, id, kind, &reply)
}

/// A runtime over `journal` whose run table holds one run.
fn one_slot(journal: Journal, owner: ScriptedOwner) -> Outcome<TestRuntime> {
    let allowed = [Scope::FileRead];
    let mut config = settings(&allowed, &allowed, 100)?;
    config.run_capacity = 1;
    Ok(restore(config, owner, clock()?, journal)?)
}

/// larry#489 beside larry#486: a full run table retires an answered, sealed run with its
/// question and answer, and the journal that is left restores, each answer judged again.
#[test]
fn sim_an_answered_run_retired_from_a_full_table_restores() -> Outcome {
    for seed in 0..64 {
        seeded(seed, || -> Outcome {
            let owner = ScriptedOwner::scripted(TENANTS.map(|byte| succeeded(operation(byte))));
            let mut runtime = one_slot(Journal::new(CAPACITY)?, owner)?;
            let issuer = runtime.principal_issuer()?;
            for byte in TENANTS {
                ask_and_approve(&mut runtime, &issuer, byte)?;
                runtime.submit(work(byte)?)?;
                let report = runtime.tick()?;
                assert_eq!(report.receipts().len(), 1, "seed {seed}: tenant {byte}");
            }
            let restored = one_slot(runtime.into_journal(), ScriptedOwner::new())?;
            for byte in TENANTS {
                assert_eq!(
                    restored.status(tenant(byte), run(byte))?,
                    Some(RunState::Completed),
                    "seed {seed}: tenant {byte}"
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}

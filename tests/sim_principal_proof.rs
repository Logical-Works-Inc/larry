//! larry#488 (CWE-290): an offer names a principal only through a proof the
//! issuer of its own runtime minted for its own tenant. A caller that builds an
//! offer cannot name a worker, so it cannot answer its question as someone else.
//!
//! Every case drives the shipped `Runtime` through `principal_issuer` and
//! `submit_protocol`; the owner is the scripted fixture double.

use crate::support;

use std::time::Duration;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::ids::{ContentDigest, WorkerId};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::protocol::{
    PrincipalProof, ProtocolCapability, ProtocolError, ProtocolOffer, ProtocolVersionRange,
};
use lgwks_larry::runtime::{Answer, Decision, Question, Subject, restore};

use support::admitted::admitted;
use support::{
    TestRuntime, clock, command_id, epoch, operation, proposal, run, runtime_with, seeded,
    settings, submit, tenant,
};

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// The offer takes a proof and nothing else: a method that took a bare worker id
/// would not coerce to this, and this file would not compile.
const TAKES_ONLY_A_PROOF: fn(ProtocolOffer, PrincipalProof) -> ProtocolOffer =
    ProtocolOffer::authenticated;

fn worker(byte: u8) -> WorkerId {
    admitted(WorkerId::from_bytes, [byte; 16])
}

fn world() -> Result<TestRuntime, Box<dyn std::error::Error>> {
    runtime_with(
        ScriptedOwner::new(),
        &[Scope::FileRead],
        &[Scope::FileRead],
        100,
    )
}

/// A client with a human at it, for the tenant of `byte`.
fn client(byte: u8) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant(byte),
        ProtocolVersionRange::new(1, 1),
        [
            ProtocolCapability::SubmitCommand,
            ProtocolCapability::HumanQuestion,
        ]
        .into_iter()
        .collect(),
        false,
        false,
    )
}

/// The `Submit` of tenant `byte`, the question about it and its approval.
fn conversation(
    byte: u8,
    respondent: WorkerId,
) -> Result<(Command, Command, Command), Box<dyn std::error::Error>> {
    let body = proposal(
        run(byte),
        tenant(byte),
        operation(byte),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    let work = submit(command_id(byte), &body)?;
    let subject = Subject::new(
        run(byte),
        operation(byte),
        work.content().digest(),
        ContentDigest::over(&[b"larry/e30/schema/approve-file-read/v1"]),
    );
    let expires = epoch()?
        .checked_add(Duration::from_secs(600))
        .ok_or("fixture expiry overflow")?;
    let scopes = [Scope::FileRead].into_iter().collect();
    let question = Question::new(subject, worker(0xA0), respondent, expires, scopes);
    let ask_id = command_id(byte.wrapping_add(1));
    let ask = Command::new(
        ask_id,
        tenant(byte),
        Vec::new(),
        CommandContent::new(
            CommandKind::Ask,
            lgwks_std::json::to_vec(&question)?.into_boxed_slice(),
        ),
    )?;
    let approval = Decision::Approve([Scope::FileRead].into_iter().collect());
    let body = Answer::new(ask_id, respondent, subject, approval);
    let answer = Command::new(
        command_id(byte.wrapping_add(2)),
        tenant(byte),
        Vec::new(),
        CommandContent::new(
            CommandKind::Answer,
            lgwks_std::json::to_vec(&body)?.into_boxed_slice(),
        ),
    )?;
    Ok((work, ask, answer))
}

/// Submits `command` and requires a foreign-proof refusal that writes nothing.
fn refused_foreign(runtime: &mut TestRuntime, offer: &ProtocolOffer, command: &Command) {
    let before = runtime.journal().len();
    let result = runtime.submit_protocol(offer, command.clone(), None);
    assert!(
        matches!(
            result,
            Err(RuntimeError::Protocol(ProtocolError::ForeignPrincipal { tenant }))
                if tenant == command.tenant()
        ),
        "a proof this runtime did not issue for this tenant: {result:?}"
    );
    assert_eq!(runtime.journal().len(), before, "nothing is written");
}

#[test]
fn sim_an_offer_takes_only_the_proof_its_runtime_issued() -> Outcome {
    for seed in 0..256_u64 {
        seeded(seed, || -> Outcome {
            let byte = u8::try_from(seed % 120)?.saturating_add(1);
            let other = byte.saturating_add(121);
            let respondent = worker(byte);
            let (work, ask, answer) = conversation(byte, respondent)?;
            let mut runtime = world()?;
            let issuer = runtime.principal_issuer()?;
            assert!(
                matches!(runtime.principal_issuer(), Err(ProtocolError::IssuerTaken)),
                "seed {seed}: the issuer is handed out once"
            );
            // Another runtime's issuer is a caller that mints its own.
            let forger = world()?.principal_issuer()?;
            let forged =
                TAKES_ONLY_A_PROOF(client(byte), forger.authenticate(tenant(byte), respondent));
            // This runtime's proof, but for another tenant.
            let borrowed =
                TAKES_ONLY_A_PROOF(client(byte), issuer.authenticate(tenant(other), respondent));
            for command in [&work, &ask, &answer] {
                refused_foreign(&mut runtime, &forged, command);
                refused_foreign(&mut runtime, &borrowed, command);
            }
            let unnamed = runtime.submit_protocol(&client(byte), ask.clone(), None);
            assert!(
                matches!(
                    unnamed,
                    Err(RuntimeError::Protocol(ProtocolError::NoPrincipal))
                ),
                "seed {seed}: an offer with no proof raises no question: {unnamed:?}"
            );

            let asker = TAKES_ONLY_A_PROOF(
                client(byte),
                issuer.authenticate(tenant(byte), worker(0xA0)),
            );
            runtime.submit_protocol(&asker, ask, None)?;
            runtime.submit_protocol(&asker, work, None)?;
            refused_foreign(&mut runtime, &forged, &answer);
            let answerer =
                TAKES_ONLY_A_PROOF(client(byte), issuer.authenticate(tenant(byte), respondent));
            runtime.submit_protocol(&answerer, answer, None)?;
            Ok(())
        })?;
    }
    Ok(())
}

/// A restart issues its own proofs: one the runtime before it minted is foreign
/// to the restored one, so nothing outlives the process that authenticated it.
#[test]
fn sim_a_restored_runtime_refuses_the_proofs_of_the_one_before_it() -> Outcome {
    for seed in 0..64_u64 {
        seeded(seed, || -> Outcome {
            let byte = u8::try_from(seed % 120)?.saturating_add(1);
            let respondent = worker(byte);
            let (work, ask, answer) = conversation(byte, respondent)?;
            let mut runtime = world()?;
            let issuer = runtime.principal_issuer()?;
            let asker = TAKES_ONLY_A_PROOF(
                client(byte),
                issuer.authenticate(tenant(byte), worker(0xA0)),
            );
            runtime.submit_protocol(&asker, ask, None)?;
            runtime.submit_protocol(&asker, work, None)?;
            let stale =
                TAKES_ONLY_A_PROOF(client(byte), issuer.authenticate(tenant(byte), respondent));

            let mut restored: TestRuntime = restore(
                settings(&[Scope::FileRead], &[Scope::FileRead], 100)?,
                ScriptedOwner::new(),
                clock()?,
                runtime.into_journal(),
            )?;
            refused_foreign(&mut restored, &stale, &answer);
            let reissued = restored.principal_issuer()?;
            let answerer = TAKES_ONLY_A_PROOF(
                client(byte),
                reissued.authenticate(tenant(byte), respondent),
            );
            restored.submit_protocol(&answerer, answer, None)?;
            Ok(())
        })?;
    }
    Ok(())
}

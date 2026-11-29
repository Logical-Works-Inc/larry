//! larry#479: a journal written before digests were framed still replays. Its records
//! hold parts, so commands and events are digested again; a digest kept inside a payload
//! (a question's effect, a receipt) is checked by the rule that wrote it.
//! Sources: CWE-345; BLAKE3 specification section 2.

mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use larry_contracts::authority::Scope;
use larry_contracts::command::{Command, CommandContent, CommandKind};
use larry_contracts::effect::ReconciliationStrategy;
use larry_contracts::event::{Event, EventKind};
use larry_contracts::ids::{ContentDigest, TenantId, WorkerId};
use larry_contracts::replay::DenialReason;
use larry_runtime::journal::{Journal, JournalEntry};
use larry_runtime::owner::fixture::ScriptedOwner;
use larry_runtime::projection::ProjectionBackend;
use larry_runtime::protocol::{
    PrincipalIssuer, ProtocolCapability, ProtocolOffer, ProtocolVersionRange,
};
use larry_runtime::runtime::{Answer, Decision, Question, Runtime, Subject, restore};

use support::admitted::admitted;
use support::{
    Client, TestRuntime, clock, command_id, epoch, operation, proposal, run, seeded, settings,
    submit, succeeded, tenant,
};

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds each simulation draws.
const SEEDS: u64 = 64;

/// BLAKE3 of the parts concatenated, as every digest was before larry#479: its recorded
/// text and the value that text decodes to.
fn unframed(parts: &[&[u8]]) -> Outcome<(String, ContentDigest)> {
    let hex = lgwks_std::hash::blake3(&parts.concat()).to_hex();
    let digest = lgwks_std::json::from_str(&format!("\"{hex}\""))?;
    Ok((hex, digest))
}

/// A client with a human at it, authenticated by `issuer` as the respondent.
fn human(issuer: &PrincipalIssuer, tenant_id: TenantId) -> ProtocolOffer {
    ProtocolOffer::new(
        tenant_id,
        ProtocolVersionRange::new(1, 1),
        BTreeSet::from([
            ProtocolCapability::SubmitCommand,
            ProtocolCapability::HumanQuestion,
        ]),
        false,
        false,
    )
    .authenticated(issuer.authenticate(tenant_id, admitted(WorkerId::from_bytes, [1; 16])))
}

/// A `Submit` of one file read by tenant `byte`, on its own run and operation.
fn work(byte: u8) -> Outcome<Command> {
    let body = proposal(
        run(byte),
        tenant(byte),
        operation(byte),
        &[Scope::FileRead],
        1,
        ReconciliationStrategy::Queryable,
    );
    submit(command_id(byte), &body)
}

/// Asks about `subject` and approves it, as the two commands an old binary journaled.
fn approve(
    runtime: &mut TestRuntime,
    issuer: &PrincipalIssuer,
    byte: u8,
    subject: Subject,
) -> Outcome {
    let tenant_id = tenant(byte);
    let respondent = admitted(WorkerId::from_bytes, [1; 16]);
    let expires = epoch()?
        .checked_add(Duration::from_secs(600))
        .ok_or("fixture expiry overflow")?;
    let scopes = BTreeSet::from([Scope::FileRead]);
    let asked = command_id(byte.saturating_add(20));
    let question = Question::new(
        subject,
        admitted(WorkerId::from_bytes, [0xA0; 16]),
        respondent,
        expires,
        scopes.clone(),
    );
    let answer = Answer::new(asked, respondent, subject, Decision::Approve(scopes));
    for (id, kind, body) in [
        (asked, CommandKind::Ask, lgwks_std::json::to_vec(&question)?),
        (
            command_id(byte.saturating_add(40)),
            CommandKind::Answer,
            lgwks_std::json::to_vec(&answer)?,
        ),
    ] {
        let content = CommandContent::new(kind, body.into_boxed_slice());
        let command = Command::new(id, tenant_id, Vec::new(), content)?;
        runtime.submit_protocol(&human(issuer, tenant_id), command, None)?;
    }
    Ok(())
}

/// A restart over `journal`, the authority source reached.
fn restarted(journal: Journal, owner: ScriptedOwner) -> Outcome<TestRuntime> {
    let allowed = [Scope::FileRead];
    let mut runtime: TestRuntime =
        restore(settings(&allowed, &allowed, 100)?, owner, clock()?, journal)?;
    let current = runtime.fence().epoch()?;
    runtime.fence_mut().authenticate(current)?;
    Ok(runtime)
}

/// A new runtime over `owner`.
fn fresh(owner: ScriptedOwner) -> Outcome<TestRuntime> {
    let allowed = [Scope::FileRead];
    Ok(Runtime::new(
        settings(&allowed, &allowed, 100)?,
        owner,
        clock()?,
    )?)
}

/// For 64 seeds and two tenants, a question and answer that name an effect by its old
/// digest are restored, and release that effect after the restart. The tenant whose
/// approval named other bytes is denied.
#[test]
fn sim_an_approval_recorded_before_framing_still_releases_its_effect() -> Outcome {
    for seed in 0..SEEDS {
        seeded(seed, || -> Outcome {
            let mut runtime = fresh(ScriptedOwner::new())?;
            let tag = [CommandKind::Submit.tag()];
            let (_, exact) = unframed(&[&tag, work(1)?.content().payload()])?;
            let (_, other) = unframed(&[&tag, b"some other effect"])?;
            let (_, schema) = unframed(&[b"larry/e30/schema/approve-file-read/v1"])?;
            let issuer = runtime.principal_issuer()?;
            for (byte, effect) in [(1, exact), (2, other)] {
                let subject = Subject::new(run(byte), operation(byte), effect, schema);
                approve(&mut runtime, &issuer, byte, subject)?;
            }

            let owner = ScriptedOwner::scripted([succeeded(operation(1))]);
            let mut runtime = restarted(runtime.into_journal(), owner)?;
            let issuer = runtime.principal_issuer()?;
            for byte in [1, 2] {
                runtime.submit_protocol(&human(&issuer, tenant(byte)), work(byte)?, None)?;
            }
            let report = runtime.tick()?;
            assert_eq!(report.authorized(), &[operation(1)], "seed {seed}");
            assert_eq!(
                report.denied(),
                &[(operation(2), DenialReason::NotApproved)],
                "seed {seed}"
            );
            Ok(())
        })?;
    }
    Ok(())
}

/// `journal` again, its recorded receipt's `now` digest text replaced by `then`.
fn rewritten(journal: &Journal, now: &str, then: &str) -> Outcome<Journal> {
    let mut rebuilt = Journal::new(journal.capacity())?;
    for entry in journal.entries() {
        match *entry {
            JournalEntry::Command(ref command) => {
                rebuilt.accept_command(command.clone())?;
            }
            JournalEntry::Event(ref event) => {
                let mut payload = event.payload().to_vec();
                if event.kind() == EventKind::TerminalReceiptPublished {
                    let text = String::from_utf8(payload)?;
                    assert!(text.contains(now), "the receipt records its digest");
                    payload = text.replace(now, then).into_bytes();
                }
                rebuilt.record(Event::new(
                    event.tenant(),
                    event.run(),
                    event.sequence(),
                    event.causal_parents().to_vec(),
                    event.kind(),
                    payload.into_boxed_slice(),
                )?)?;
            }
            _ => return Err("an entry kind this rewrite does not know".into()),
        }
    }
    Ok(rebuilt)
}

/// For 64 seeds, a journal whose receipt carries the old digest restores with that
/// receipt published. A receipt carrying any other digest is refused.
#[test]
fn sim_a_receipt_recorded_before_framing_restores() -> Outcome {
    for seed in 0..SEEDS {
        seeded(seed, || -> Outcome {
            let mut runtime = fresh(ScriptedOwner::scripted([succeeded(operation(1))]))?;
            runtime.submit(work(1)?)?;
            let report = runtime.tick()?;
            let receipt = *report.receipts().first().ok_or("one receipt published")?;
            let (then, _) = unframed(&[
                receipt.operation().as_bytes(),
                receipt.run().as_bytes(),
                receipt.tenant().as_bytes(),
                &[receipt.disposition().tag()],
            ])?;
            let now = receipt.digest().to_string();
            let journal = runtime.into_journal();

            let old = rewritten(&journal, &now, &then)?;
            let restored = restarted(old, ScriptedOwner::new())?;
            assert!(
                restored.projection().has_receipt(operation(1)),
                "seed {seed}"
            );

            let (forged, _) = unframed(&[b"another receipt"])?;
            let tampered = rewritten(&journal, &now, &forged)
                .and_then(|journal| restarted(journal, ScriptedOwner::new()));
            assert!(tampered.is_err(), "seed {seed}: a wrong digest is refused");
            Ok(())
        })?;
    }
    Ok(())
}

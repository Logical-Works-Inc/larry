//! larry#486: a restore folds each record against what the records before it support, and
//! refuses a forged from-state, outcome, receipt, question or answer.
//!
//! The forger is the one the issue names: a writer of the state directory, who rewrites
//! the journal file and computes a valid chain over it again. The key of larry#487 shuts
//! that out of a keyed file, so what is left is a file adopted from before the key, a
//! writer that holds the key, and a runtime that writes a false record. Every case starts
//! from a journal the shipped runtime wrote for three tenants, changes one claim, writes
//! the file back through the same record store, and adopts it as a first start does.
//! Sources: CWE-345 (insufficient verification of data authenticity), CWE-639.

use crate::older_record;
use crate::support;

#[path = "sim_forged_restore/records.rs"]
mod records;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::{
    EffectIntent, EffectOutcome, ReconciliationStrategy, TerminalDisposition, TerminalReceipt,
};
use lgwks_larry::contracts::event::EventKind;
use lgwks_larry::contracts::ids::{CommandId, ContentDigest, TenantId, WorkerId};
use lgwks_larry::contracts::state::{RunState, TransitionEvent};
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry, JournalKey};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::payload::{
    CommandRefusal, OutcomePayload, ReceiptPayload, TransitionPayload,
};
use lgwks_larry::runtime::projection::{FoldProjection, ProjectionBackend};
use lgwks_larry::runtime::protocol::{PrincipalIssuer, ProtocolOffer};
use lgwks_larry::runtime::{Answer, Decision, Question, QuestionError, Subject, restore};
use lgwks_std::json::Value;

use support::admitted::admitted;
use support::temp_dir::TempDir;
use support::{
    Client, TestRuntime, clock, command_id, epoch, file_read as work, human_as, operation, run,
    seeded, settings, succeeded, tenant, unknown,
};

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds the forgery simulation draws.
const SEEDS: u64 = 2_048;

/// Distinct genuine journals the seeds forge from.
const WORLDS: u64 = 8;

/// The journal ceiling every open uses.
const CAPACITY: usize = 256;

/// The host key every journal here is opened under.
const KEY: JournalKey = JournalKey::new([0x48; 32]);

/// The two tenants whose effect completed and the one whose effect is still open.
const TENANTS: [u8; 3] = [1, 2, 3];

/// The tenant whose queryable effect has an unknown outcome and no receipt.
const OPEN: u8 = 3;

/// The answer schema every genuine question names.
const SCHEMA: &[u8] = b"larry486/schema";

/// One claim a forger changes.
#[derive(Debug, Clone, Copy)]
enum Forgery {
    /// A transition from a state the run was never in.
    FromState,
    /// A reservation naming another run than the record that holds it.
    IntentRun,
    /// An outcome for an operation nothing reserved.
    OutcomeUnreserved,
    /// An outcome for another tenant's operation.
    OutcomeForeign,
    /// An outcome whose intent is not the reserved one.
    OutcomeIntent,
    /// An outcome appended after the operation's receipt.
    OutcomeAfterReceipt,
    /// A sealed receipt naming another run.
    ReceiptRun,
    /// A sealed receipt naming another tenant.
    ReceiptTenant,
    /// A sealed receipt closing another run's open effect.
    ReceiptForeign,
    /// A sealed receipt whose disposition the outcome does not resolve to.
    ReceiptDisposition,
    /// A receipt before any outcome.
    ReceiptUnobserved,
    /// The same receipt twice.
    ReceiptTwice,
    /// An answer under another tenant.
    AnswerTenant,
    /// An answer another worker was authenticated for.
    AnswerPrincipal,
    /// An answer nobody was authenticated for.
    AnswerNoPrincipal,
    /// An answer from a worker the question did not name.
    AnswerRespondent,
    /// An answer about another subject.
    AnswerSubject,
    /// An answer to a question nobody asked.
    AnswerUnasked,
    /// An approval of a scope the question did not offer.
    AnswerScope,
    /// A second answer to one question.
    AnswerTwice,
    /// A question rewritten so its asker answered it.
    AnswerSelf,
    /// A second question for an effect whose verdict is already given.
    QuestionTwice,
    /// An acceptance filed under another tenant's run.
    AcceptedRun,
    /// A refusal naming another run than the record that holds it.
    RefusedRun,
}

#[rustfmt::skip]
/// The forgeries of an answer, each refused as its own `QuestionError`.
macro_rules! answer_forgery {
    () => {
        Forgery::AnswerTenant | Forgery::AnswerPrincipal | Forgery::AnswerNoPrincipal
            | Forgery::AnswerRespondent | Forgery::AnswerSubject | Forgery::AnswerUnasked
            | Forgery::AnswerScope | Forgery::AnswerTwice | Forgery::AnswerSelf
    };
}

#[rustfmt::skip]
/// The forgeries of a state, intent, outcome, receipt or command fact, none of a question.
macro_rules! record_forgery {
    () => {
        Forgery::FromState | Forgery::IntentRun | Forgery::OutcomeUnreserved
            | Forgery::OutcomeForeign | Forgery::OutcomeIntent | Forgery::OutcomeAfterReceipt
            | Forgery::ReceiptRun | Forgery::ReceiptTenant | Forgery::ReceiptForeign
            | Forgery::ReceiptDisposition | Forgery::ReceiptUnobserved | Forgery::ReceiptTwice
            | Forgery::AcceptedRun | Forgery::RefusedRun
    };
}

/// Every forgery.
const FORGERIES: [Forgery; 24] = [
    Forgery::FromState,
    Forgery::IntentRun,
    Forgery::OutcomeUnreserved,
    Forgery::OutcomeForeign,
    Forgery::OutcomeIntent,
    Forgery::OutcomeAfterReceipt,
    Forgery::ReceiptRun,
    Forgery::ReceiptTenant,
    Forgery::ReceiptForeign,
    Forgery::ReceiptDisposition,
    Forgery::ReceiptUnobserved,
    Forgery::ReceiptTwice,
    Forgery::AnswerTenant,
    Forgery::AnswerPrincipal,
    Forgery::AnswerNoPrincipal,
    Forgery::AnswerRespondent,
    Forgery::AnswerSubject,
    Forgery::AnswerUnasked,
    Forgery::AnswerScope,
    Forgery::AnswerTwice,
    Forgery::AnswerSelf,
    Forgery::QuestionTwice,
    Forgery::AcceptedRun,
    Forgery::RefusedRun,
];

fn worker(byte: u8) -> WorkerId {
    admitted(WorkerId::from_bytes, [byte; 16])
}

/// The one worker every question names.
fn respondent() -> WorkerId {
    worker(1)
}

/// A client with a human at it, proved to be [`respondent`] by `issuer`.
fn human(issuer: &PrincipalIssuer, tenant_id: TenantId) -> ProtocolOffer {
    human_as(issuer, tenant_id, respondent())
}

/// The identity of tenant `byte`'s question.
fn asked(byte: u8) -> CommandId {
    command_id(byte.saturating_add(10))
}

/// The identity of tenant `byte`'s answer.
fn answered(byte: u8) -> CommandId {
    command_id(byte.saturating_add(20))
}

/// What tenant `byte`'s question is about, under the answer schema `schema`.
fn subject(byte: u8, schema: &[u8]) -> Outcome<Subject> {
    Ok(Subject::new(
        run(byte),
        operation(byte),
        work(byte)?.content().digest(),
        ContentDigest::over(&[schema]),
    ))
}

fn question(byte: u8, requester: WorkerId) -> Outcome<Question> {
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

fn approve_read() -> Decision {
    Decision::Approve(BTreeSet::from([Scope::FileRead]))
}

fn restarted(journal: Journal, owner: ScriptedOwner) -> Result<TestRuntime, RuntimeError> {
    let allowed = [Scope::FileRead];
    let (Ok(config), Ok(at)) = (settings(&allowed, &allowed, 100), clock()) else {
        return Err(RuntimeError::JournalFull { capacity: 0 });
    };
    restore(config, owner, at, journal)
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
fn ask_and_approve(runtime: &mut TestRuntime, issuer: &PrincipalIssuer, byte: u8) -> Outcome {
    let offer = human(issuer, tenant(byte));
    let ask = question(byte, worker(0xA0))?;
    send(runtime, &offer, byte, asked(byte), CommandKind::Ask, &ask)?;
    let seen = subject(byte, SCHEMA)?;
    let reply = Answer::new(asked(byte), respondent(), seen, approve_read());
    let (id, kind) = (answered(byte), CommandKind::Answer);
    send(runtime, &offer, byte, id, kind, &reply)
}

/// The journal the shipped runtime writes at `path`: every tenant asks, is approved and
/// submits; two effects complete and [`OPEN`]'s stays unknown.
fn honest(path: &Path) -> Outcome<Vec<Value>> {
    let owner = ScriptedOwner::scripted([
        succeeded(operation(1)),
        succeeded(operation(2)),
        unknown(operation(OPEN)),
    ]);
    let mut runtime = restarted(Journal::open(path, CAPACITY, &KEY)?, owner)?;
    let issuer = runtime.principal_issuer()?;
    for byte in TENANTS {
        ask_and_approve(&mut runtime, &issuer, byte)?;
    }
    for byte in TENANTS {
        runtime.submit(work(byte)?)?;
    }
    let report = runtime.tick()?;
    assert_eq!(report.receipts().len(), 2, "two effects completed");
    assert_eq!(
        runtime.projection().run_state(run(OPEN)),
        Some(RunState::Reconciling),
        "one effect stays open"
    );
    drop(runtime);
    // The file as the runtime keyed it restores before anyone touches it.
    restarted(Journal::open(path, CAPACITY, &KEY)?, ScriptedOwner::new())?;
    records::read(path)
}

/// A `tenant_byte` receipt for `operation_byte` on `run_byte`, sealed as the runtime
/// seals one.
fn receipt(
    operation_byte: u8,
    run_byte: u8,
    tenant_byte: u8,
    disposition: TerminalDisposition,
) -> ReceiptPayload {
    ReceiptPayload::new(TerminalReceipt::publish(
        operation(operation_byte),
        run(run_byte),
        tenant(tenant_byte),
        disposition,
    ))
}

/// Rewrites tenant `byte`'s recorded receipt as `claim`.
fn forge_receipt(history: &mut [Value], byte: u8, claim: &ReceiptPayload) -> Outcome {
    let index = records::event(history, EventKind::TerminalReceiptPublished, run(byte))?;
    records::set_body(records::at(history, index)?, "Event", claim)
}

/// Rewrites tenant `byte`'s answer body.
fn forge_answer(history: &mut [Value], byte: u8, answer: &Answer) -> Outcome {
    let index = records::command(history, answered(byte))?;
    records::set_body(records::at(history, index)?, "Command", answer)
}

/// Rewrites the principal recorded beside tenant `byte`'s answer.
fn forge_principal(history: &mut [Value], byte: u8, principal: WorkerId) -> Outcome {
    let index = records::command(history, answered(byte))?;
    let value = records::json(&principal)?;
    records::set(records::at(history, index)?, "Command", "principal", value)
}

/// Rewrites tenant `byte`'s recorded outcome, or the reservation's run.
fn forge_outcome(history: &mut Vec<Value>, forgery: Forgery, byte: u8, other: u8) -> Outcome {
    // The open effect is the one a permanent strategy would close.
    let held = if matches!(forgery, Forgery::OutcomeIntent) {
        OPEN
    } else {
        byte
    };
    let index = records::event(history, EventKind::EffectOutcomeRecorded, run(held))?;
    if matches!(forgery, Forgery::OutcomeAfterReceipt) {
        return records::append_event(history, index, run(byte));
    }
    let claim: OutcomePayload = records::body(records::at(history, index)?, "Event")?;
    let held = claim.intent;
    let mut named = held.operation();
    let mut strategy = held.strategy();
    let mut outcome = claim.outcome;
    if matches!(forgery, Forgery::OutcomeIntent) {
        strategy = ReconciliationStrategy::AlwaysCompensate;
    } else {
        named = if matches!(forgery, Forgery::OutcomeForeign) {
            operation(other)
        } else {
            operation(0x77)
        };
        outcome = EffectOutcome::Succeeded { operation: named };
    }
    // A holder cannot write a field of an intent, so the forger constructs one.
    let mut intent = EffectIntent::new(
        held.id(),
        named,
        held.run(),
        held.tenant(),
        strategy,
        held.admission_epoch(),
    );
    if let Some(binding) = held.binding() {
        intent = intent.with_binding(*binding);
    }
    let claim = OutcomePayload::new(intent, outcome, claim.dispatches);
    records::set_body(records::at(history, index)?, "Event", &claim)
}

/// Applies `forgery` to tenant `byte`'s history; `other` is the other completed tenant.
fn forge(history: &mut Vec<Value>, forgery: Forgery, byte: u8, other: u8) -> Outcome {
    let succeeded = TerminalDisposition::Succeeded;
    match forgery {
        Forgery::FromState => {
            let index = records::event(history, EventKind::StateTransition, run(byte))?;
            let claim = TransitionPayload::new(
                TransitionEvent::Complete,
                RunState::Finalizing,
                RunState::Completed,
            );
            records::set_body(records::at(history, index)?, "Event", &claim)
        }
        Forgery::IntentRun => {
            let index = records::event(history, EventKind::EffectIntentRecorded, run(byte))?;
            let record = records::at(history, index)?;
            let mut claim: Value = records::body(record, "Event")?;
            let named = records::json(&run(other))?;
            records::set(&mut claim, "intent", "run", named)?;
            records::set_body(record, "Event", &claim)
        }
        Forgery::OutcomeUnreserved
        | Forgery::OutcomeForeign
        | Forgery::OutcomeIntent
        | Forgery::OutcomeAfterReceipt => forge_outcome(history, forgery, byte, other),
        Forgery::ReceiptRun => forge_receipt(history, byte, &receipt(byte, other, byte, succeeded)),
        Forgery::ReceiptTenant => {
            forge_receipt(history, byte, &receipt(byte, byte, other, succeeded))
        }
        Forgery::ReceiptForeign => {
            forge_receipt(history, byte, &receipt(OPEN, byte, byte, succeeded))
        }
        Forgery::ReceiptDisposition => {
            let failed = TerminalDisposition::Failed;
            forge_receipt(history, byte, &receipt(byte, byte, byte, failed))
        }
        Forgery::ReceiptUnobserved => {
            let index = records::event(history, EventKind::EffectOutcomeRecorded, run(byte))?;
            let record = records::at(history, index)?;
            let kind = records::json(&EventKind::TerminalReceiptPublished)?;
            records::set(record, "Event", "kind", kind)?;
            records::set_body(record, "Event", &receipt(byte, byte, byte, succeeded))
        }
        Forgery::ReceiptTwice => {
            let index = records::event(history, EventKind::TerminalReceiptPublished, run(byte))?;
            records::append_event(history, index, run(byte))
        }
        Forgery::AcceptedRun | Forgery::RefusedRun => {
            forge_command_fact(history, forgery, byte, other)
        }
        answer_forgery!() | Forgery::QuestionTwice => forge_question(history, forgery, byte, other),
    }
}

/// Points tenant `byte`'s first acceptance at `other`'s run, as itself or turned into a
/// refusal of that command.
fn forge_command_fact(history: &mut [Value], forgery: Forgery, byte: u8, other: u8) -> Outcome {
    let index = records::event(history, EventKind::CommandAccepted, run(byte))?;
    let record = records::at(history, index)?;
    let mut claim: Value = records::body(record, "Event")?;
    let fields = claim.as_object_mut().ok_or("an acceptance body")?;
    fields.insert("run".to_owned(), records::json(&run(other))?);
    if matches!(forgery, Forgery::RefusedRun) {
        fields.remove("kind");
        fields.insert(
            "reason".to_owned(),
            records::json(&CommandRefusal::NoScope)?,
        );
        let kind = records::json(&EventKind::CommandRefused)?;
        records::set(record, "Event", "kind", kind)?;
    }
    records::set_body(record, "Event", &claim)
}

/// Applies a forged question or answer to tenant `byte`'s history.
fn forge_question(history: &mut Vec<Value>, forgery: Forgery, byte: u8, other: u8) -> Outcome {
    let exact = subject(byte, SCHEMA)?;
    let reply = |who: WorkerId, decision: Decision| Answer::new(asked(byte), who, exact, decision);
    match forgery {
        Forgery::AnswerTenant => {
            let index = records::command(history, answered(byte))?;
            let named = records::json(&tenant(other))?;
            records::set(records::at(history, index)?, "Command", "tenant", named)
        }
        Forgery::AnswerPrincipal => forge_principal(history, byte, worker(9)),
        Forgery::AnswerNoPrincipal => {
            let index = records::command(history, answered(byte))?;
            records::members(records::at(history, index)?, "Command")?.remove("principal");
            Ok(())
        }
        Forgery::AnswerRespondent => {
            forge_answer(history, byte, &reply(worker(9), approve_read()))?;
            forge_principal(history, byte, worker(9))
        }
        Forgery::AnswerSubject => {
            let seen = subject(byte, b"larry486/another-schema")?;
            let claim = Answer::new(asked(byte), respondent(), seen, approve_read());
            forge_answer(history, byte, &claim)
        }
        Forgery::AnswerUnasked => {
            let claim = Answer::new(command_id(0x77), respondent(), exact, approve_read());
            forge_answer(history, byte, &claim)
        }
        Forgery::AnswerScope => {
            let wide = Decision::Approve(BTreeSet::from([Scope::FileRead, Scope::FileWrite]));
            forge_answer(history, byte, &reply(respondent(), wide))
        }
        Forgery::AnswerTwice => records::append_command(history, answered(byte), command_id(0x78)),
        Forgery::AnswerSelf => {
            let index = records::command(history, asked(byte))?;
            let claim = question(byte, respondent())?;
            records::set_body(records::at(history, index)?, "Command", &claim)
        }
        Forgery::QuestionTwice => records::append_command(history, asked(byte), command_id(0x79)),
        record_forgery!() => Err(format!("{forgery:?} forges no question or answer").into()),
    }
}

/// Folds `journal` record by record up to its first refused fact, which must leave the
/// view exactly as it found it.
fn assert_refused_fact_applies_nothing(journal: &Journal, seed: u64) {
    let mut view = FoldProjection::new(64);
    for entry in journal.entries() {
        if let JournalEntry::Event(ref fact) = *entry {
            let before = format!("{view:?}");
            if view.apply(fact).is_err() {
                assert_eq!(format!("{view:?}"), before, "seed {seed}: nothing applied");
                return;
            }
        }
    }
}

/// The claim the fold says an effect record or a question made falsely.
fn claimed(forgery: Forgery) -> Option<&'static str> {
    Some(match forgery {
        Forgery::IntentRun => "a reservation naming another run",
        Forgery::OutcomeUnreserved | Forgery::OutcomeForeign | Forgery::ReceiptForeign => {
            "an effect the run never reserved"
        }
        Forgery::OutcomeIntent => "an outcome under another intent than the reserved one",
        Forgery::OutcomeAfterReceipt => "an outcome after the effect's receipt",
        Forgery::ReceiptRun => "a receipt naming another run",
        Forgery::ReceiptTenant => "a receipt naming another tenant",
        Forgery::ReceiptDisposition | Forgery::ReceiptUnobserved => {
            "a receipt its recorded outcome does not resolve to"
        }
        Forgery::QuestionTwice => "a second question for one effect",
        Forgery::AcceptedRun => "an acceptance naming another run",
        Forgery::RefusedRun => "a refusal naming another run",
        Forgery::FromState | Forgery::ReceiptTwice | answer_forgery!() => return None,
    })
}

/// Whether `cause` is the admission check the forged answer fails.
fn fails(forgery: Forgery, cause: &QuestionError) -> bool {
    match forgery {
        Forgery::AnswerTenant
        | Forgery::AnswerPrincipal
        | Forgery::AnswerRespondent
        | Forgery::AnswerSubject => matches!(*cause, QuestionError::BindingMismatch { .. }),
        Forgery::AnswerNoPrincipal => matches!(*cause, QuestionError::UnboundPrincipal { .. }),
        Forgery::AnswerUnasked => matches!(*cause, QuestionError::UnknownQuestion { .. }),
        Forgery::AnswerScope => matches!(*cause, QuestionError::ScopeOutsideQuestion { .. }),
        Forgery::AnswerTwice => matches!(*cause, QuestionError::AlreadyAnswered { .. }),
        Forgery::AnswerSelf => matches!(*cause, QuestionError::RequesterIsRespondent),
        record_forgery!() | Forgery::QuestionTwice => false,
    }
}

/// Whether `error` is the refusal `forgery` earns, and one a recovery sets the journal
/// aside for.
fn names(forgery: Forgery, error: &RuntimeError) -> bool {
    let named = if let RuntimeError::FoldDivergence {
        recorded: RunState::Finalizing,
        rederived: RunState::Draft,
        ..
    } = *error
    {
        matches!(forgery, Forgery::FromState)
    } else if let RuntimeError::ForgedRecord { claim, .. } = *error {
        claimed(forgery) == Some(claim)
    } else if let RuntimeError::ForgedAnswer { ref cause, .. } = *error {
        fails(forgery, cause)
    } else {
        matches!(*error, RuntimeError::ReceiptAlreadyPublished { .. })
            && matches!(forgery, Forgery::ReceiptTwice)
    };
    named && error.refuses_the_record()
}

/// Builds each world's genuine journal once.
fn worlds(root: &Path) -> Outcome<Vec<Vec<Value>>> {
    (0..WORLDS)
        .map(|world| {
            let path: PathBuf = root.join(format!("honest-{world}.journal"));
            seeded(world, || honest(&path))
        })
        .collect()
}

/// The runtime journals who was authenticated beside each answer and beside no other
/// command.
fn assert_principals_beside_answers(history: &[Value]) -> Outcome {
    let expected = records::json(&respondent())?;
    for byte in TENANTS {
        for (id, principal) in [(answered(byte), Some(&expected)), (asked(byte), None)] {
            let index = records::command(history, id)?;
            let recorded = history
                .get(index)
                .and_then(|record| record.get("Command"))
                .and_then(|command| command.get("principal"));
            assert_eq!(recorded, principal, "the principal beside {id}");
        }
    }
    Ok(())
}

/// For every seed: one claim of one tenant is forged in the file and the restart is
/// refused with that claim's typed error, twice, leaving the file as the forger left it.
#[test]
fn sim_each_forged_record_class_is_refused_at_restore() -> Outcome {
    let dir = TempDir::new()?;
    let worlds = worlds(dir.path())?;
    for (world, history) in (0..WORLDS).zip(&worlds) {
        seeded(world, || assert_principals_beside_answers(history))?;
    }
    let count = u64::try_from(FORGERIES.len())?;
    let mut accepted = BTreeSet::new();
    for seed in 0..SEEDS {
        let world = seed % WORLDS;
        let drawn = seed.checked_div(WORLDS).ok_or("worlds")?;
        let forgery = *FORGERIES
            .get(usize::try_from(drawn % count)?)
            .ok_or("a forgery")?;
        let pass = drawn.checked_div(count).ok_or("forgeries")?;
        let (byte, other) = if pass.is_multiple_of(2) {
            (1, 2)
        } else {
            (2, 1)
        };
        let mut history = worlds
            .get(usize::try_from(world)?)
            .ok_or("a world")?
            .clone();
        let path = dir.path().join(format!("forged-{seed}.journal"));
        seeded(world, || -> Outcome {
            forge(&mut history, forgery, byte, other)?;
            records::write(&path, &history)?;
            let written = std::fs::read(&path)?;
            for _attempt in 0..2 {
                let journal = Journal::adopt(&path, CAPACITY, &KEY)?;
                assert_refused_fact_applies_nothing(&journal, seed);
                match restarted(journal, ScriptedOwner::new()) {
                    Ok(_restored) => {
                        accepted.insert(format!("{forgery:?}"));
                    }
                    Err(refused) => assert!(
                        names(forgery, &refused),
                        "seed {seed}: {forgery:?} refused as {refused:?}"
                    ),
                }
            }
            assert_eq!(
                std::fs::read(&path)?,
                written,
                "seed {seed}: a refused restore writes nothing"
            );
            Ok(())
        })?;
        std::fs::remove_file(&path)?;
    }
    assert_eq!(accepted, BTreeSet::new(), "forged histories that restored");
    Ok(())
}

/// For every world: the genuine journal, written back through the same forger's path,
/// restores; a restart cut off before its first tick restores to the same view again; and
/// a torn tail a killed writer left changes nothing.
#[test]
fn sim_an_honest_journal_restores_and_restores_again() -> Outcome {
    let dir = TempDir::new()?;
    let worlds = worlds(dir.path())?;
    for (world, history) in (0..WORLDS).zip(worlds) {
        let path = dir.path().join(format!("again-{world}.journal"));
        seeded(world, || -> Outcome {
            records::write(&path, &history)?;
            let written = std::fs::read(&path)?;
            let view = |runtime: &TestRuntime| format!("{:?}", runtime.projection());
            let first = restarted(Journal::adopt(&path, CAPACITY, &KEY)?, ScriptedOwner::new())?;
            let seen = view(&first);
            assert_eq!(first.projection().receipts().len(), 2, "world {world}");
            drop(first);
            let again = restarted(Journal::adopt(&path, CAPACITY, &KEY)?, ScriptedOwner::new())?;
            assert_eq!(view(&again), seen, "world {world}: the same view again");
            drop(again);
            assert_eq!(
                std::fs::read(&path)?,
                written,
                "world {world}: a restore writes nothing"
            );
            let mut torn = written.clone();
            let cut = usize::try_from(world)?.saturating_add(3);
            torn.extend_from_slice(written.get(..cut).ok_or("the file holds a frame")?);
            std::fs::write(&path, torn)?;
            let repaired = restarted(Journal::adopt(&path, CAPACITY, &KEY)?, ScriptedOwner::new())?;
            assert_eq!(
                view(&repaired),
                seen,
                "world {world}: a torn tail is not a fact"
            );
            Ok(())
        })?;
    }
    Ok(())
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

/// An owner that answers about another operation: the answer is never journaled, so the
/// journal the runtime leaves still restores.
#[test]
fn sim_an_owner_answer_for_another_operation_is_never_journaled() -> Outcome {
    for seed in 0..64 {
        seeded(seed, || -> Outcome {
            let dir = TempDir::new()?;
            let path = dir.path().join("owner.journal");
            let owner = ScriptedOwner::scripted([succeeded(operation(2))]);
            let mut runtime = restarted(Journal::open(&path, CAPACITY, &KEY)?, owner)?;
            runtime.submit(work(1)?)?;
            let report = runtime.tick()?;
            assert_eq!(report.receipts(), &[], "seed {seed}: nothing closes");
            assert_eq!(report.refused().len(), 1, "seed {seed}: it is refused");
            drop(runtime);
            let journal = Journal::open(&path, CAPACITY, &KEY)?;
            let observed = journal.entries().iter().any(|entry| {
                matches!(*entry, JournalEntry::Event(ref fact)
                    if fact.kind() == EventKind::EffectOutcomeRecorded)
            });
            assert!(!observed, "seed {seed}: no outcome is recorded");
            restarted(journal, ScriptedOwner::new())?;
            Ok(())
        })?;
    }
    Ok(())
}

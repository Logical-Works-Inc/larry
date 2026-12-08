//! A decoded contract record is one its constructor would build (larry#478). Sources:
//! CWE-502 (deserialization of untrusted data) and CWE-345 (insufficient verification of
//! data authenticity): a stored digest is a claim, so every decode derives it again.

#[path = "support/admitted.rs"]
mod admitted;

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use admitted::admitted;
use lgwks_larry::contracts::authority::{
    Budget, BudgetUnit, Grant, MAX_DELEGATION_DEPTH, Scope, SecurityEpoch,
};
use lgwks_larry::contracts::binding::{EffectBinding, EffectTarget, PayloadHasher, ResolvedEffect};
use lgwks_larry::contracts::command::{Command, CommandContent, CommandKind};
use lgwks_larry::contracts::effect::{
    EffectIntent, ReconciliationStrategy, TerminalDisposition, TerminalReceipt,
};
use lgwks_larry::contracts::error::{AuthorityError, OrderingError};
use lgwks_larry::contracts::event::{
    CausalRef, Event, EventKind, EventSequence, MAX_CAUSAL_PARENTS,
};
use lgwks_larry::contracts::ids::{
    CommandId, ContentDigest, EffectId, OperationId, RunId, TenantId, WorkerId,
};
use lgwks_std::json::serde::Serialize;
use lgwks_std::json::serde::de::DeserializeOwned;
use lgwks_std::json::{self, Value};
use lgwks_std::seeded::Seeded;

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The record as JSON with the member at `path` replaced by `forged`.
fn forge<T: Serialize>(record: &T, path: &[&str], forged: &impl Serialize) -> Outcome<String> {
    let mut value: Value = json::from_str(&json::to_string(record)?)?;
    let mut slot = &mut value;
    for member in path {
        slot = slot
            .get_mut(*member)
            .ok_or_else(|| format!("no member {member}"))?;
    }
    *slot = json::from_str(&json::to_string(forged)?)?;
    Ok(json::to_string(&value)?)
}

/// Asserts that `text` is refused as a `T` for the reason `expected` states.
fn assert_refused<T: DeserializeOwned>(text: &str, expected: &str) {
    let told = json::from_str::<T>(text)
        .err()
        .map(|error| error.to_string());
    assert!(
        told.as_deref().is_some_and(|told| told.contains(expected)),
        "wanted `{expected}`, got {told:?} for {text}"
    );
}

/// The message of a stored digest that its record does not derive.
fn mismatch(record: &str, stored: ContentDigest, derived: ContentDigest) -> String {
    format!("stored {record} digest {stored} does not match its content, which derives {derived}")
}

/// A grant of `tenant` at `depth`, or the constructor's refusal.
fn grant(tenant: TenantId, depth: u8) -> Result<Grant, AuthorityError> {
    Grant::new(
        tenant,
        admitted(WorkerId::from_bytes, [2; 16]),
        BTreeSet::from([Scope::FileRead]),
        Budget::new(7, BudgetUnit::Tokens),
        SystemTime::UNIX_EPOCH,
        depth,
    )
}

/// A command of `tenant` over `payload`, citing `parents`.
fn command(
    tenant: TenantId,
    parents: Vec<CausalRef>,
    payload: &[u8],
) -> Result<Command, OrderingError> {
    Command::new(
        admitted(CommandId::from_bytes, [3; 16]),
        tenant,
        parents,
        CommandContent::new(CommandKind::Submit, payload.into()),
    )
}

/// An event of `tenant` over `payload`, citing `parents`.
fn event(
    tenant: TenantId,
    parents: Vec<CausalRef>,
    payload: &[u8],
) -> Result<Event, OrderingError> {
    Event::new(
        tenant,
        admitted(RunId::from_bytes, [4; 16]),
        EventSequence::FIRST,
        parents,
        EventKind::StateTransition,
        payload.into(),
    )
}

/// A terminal receipt of `tenant` with `disposition`.
fn receipt(tenant: TenantId, disposition: TerminalDisposition) -> TerminalReceipt {
    TerminalReceipt::publish(
        admitted(OperationId::from_bytes, [5; 16]),
        admitted(RunId::from_bytes, [4; 16]),
        tenant,
        disposition,
    )
}

/// A display binding pinned at `revision`.
fn binding(revision: u64) -> Outcome<EffectBinding> {
    let body = PayloadHasher::start().chunk(b"body")?.finish();
    let target = EffectTarget::new(b"resource@1", b"", b"to", b"account", body, b"adapter@1")?;
    let valid_until = SystemTime::UNIX_EPOCH
        .checked_add(Duration::new(90, 7))
        .ok_or("the host holds ninety seconds past the epoch")?;
    Ok(EffectBinding::new(
        ResolvedEffect::new(target, 1, SecurityEpoch::INITIAL),
        ContentDigest::over(&[b"approval"]),
        revision,
        valid_until,
    ))
}

#[test]
fn a_decoded_grant_past_max_depth_is_refused() -> Outcome {
    let tenant = admitted(TenantId::from_bytes, [1; 16]);
    let held = grant(tenant, MAX_DELEGATION_DEPTH)?;
    assert_eq!(json::from_str::<Grant>(&json::to_string(&held)?)?, held);
    for depth in [MAX_DELEGATION_DEPTH.saturating_add(1), 200, u8::MAX] {
        assert_refused::<Grant>(
            &forge(&held, &["delegation_depth"], &depth)?,
            &format!("delegation depth {depth} exceeds the maximum of {MAX_DELEGATION_DEPTH}"),
        );
    }
    Ok(())
}

#[test]
fn a_decoded_command_with_a_tampered_digest_is_refused() -> Outcome {
    let tenant = admitted(TenantId::from_bytes, [1; 16]);
    let held = command(tenant, Vec::new(), b"run the tests")?;
    assert_eq!(json::from_str::<Command>(&json::to_string(&held)?)?, held);
    let forged = ContentDigest::over(&[b"forged"]);
    assert_refused::<Command>(
        &forge(&held, &["envelope_digest"], &forged)?,
        &mismatch("command envelope", forged, held.envelope_digest()),
    );
    let content = held.content().digest();
    assert_refused::<Command>(
        &forge(&held, &["content", "digest"], &forged)?,
        &mismatch("command content", forged, content),
    );
    assert_refused::<CommandContent>(
        &forge(held.content(), &["digest"], &forged)?,
        &mismatch("command content", forged, content),
    );
    // The bytes change and the stored digest does not: the same refusal.
    let other = CommandContent::new(CommandKind::Submit, (*b"delete the tests").into());
    assert_refused::<Command>(
        &forge(&held, &["content", "payload"], &other.payload())?,
        &mismatch("command content", content, other.digest()),
    );
    // Another tenant's envelope keeps the content but not the envelope digest.
    let neighbour = command(
        admitted(TenantId::from_bytes, [9; 16]),
        Vec::new(),
        b"run the tests",
    )?;
    assert_refused::<Command>(
        &forge(&held, &["tenant"], &neighbour.tenant())?,
        &mismatch(
            "command envelope",
            held.envelope_digest(),
            neighbour.envelope_digest(),
        ),
    );
    Ok(())
}

#[test]
fn a_decoded_event_receipt_or_binding_with_a_tampered_digest_is_refused() -> Outcome {
    let tenant = admitted(TenantId::from_bytes, [1; 16]);
    let forged = ContentDigest::over(&[b"forged"]);

    let fact = event(tenant, Vec::new(), b"fact")?;
    assert_eq!(json::from_str::<Event>(&json::to_string(&fact)?)?, fact);
    assert_refused::<Event>(
        &forge(&fact, &["payload_digest"], &forged)?,
        &mismatch("event payload", forged, fact.payload_digest()),
    );

    let closed = receipt(tenant, TerminalDisposition::Failed);
    assert_eq!(
        json::from_str::<TerminalReceipt>(&json::to_string(&closed)?)?,
        closed
    );
    // A failure rewritten into a success keeps the failure's digest.
    let rewritten = receipt(tenant, TerminalDisposition::Succeeded);
    assert_refused::<TerminalReceipt>(
        &forge(&closed, &["disposition"], &TerminalDisposition::Succeeded)?,
        &mismatch("terminal receipt", closed.digest(), rewritten.digest()),
    );

    let shown = binding(1)?;
    assert_eq!(
        json::from_str::<EffectBinding>(&json::to_string(&shown)?)?,
        shown
    );
    let later = binding(2)?;
    let told = mismatch("effect binding", shown.digest(), later.digest());
    assert_refused::<EffectBinding>(&forge(&shown, &["policy_revision"], &2_u64)?, &told);
    // The binding is refused where it is nested, inside a journaled intent.
    let intent = EffectIntent::new(
        admitted(EffectId::from_bytes, [6; 16]),
        admitted(OperationId::from_bytes, [5; 16]),
        admitted(RunId::from_bytes, [4; 16]),
        tenant,
        ReconciliationStrategy::RequiresHuman,
        SecurityEpoch::INITIAL,
    )
    .with_binding(shown);
    assert_refused::<EffectIntent>(
        &forge(&intent, &["binding", "policy_revision"], &2_u64)?,
        &told,
    );
    Ok(())
}

/// For 512 seeds, a drawn delegation depth and a drawn list of causal citations, duplicates
/// included, decode exactly when the constructor accepts them, to the constructor's value,
/// and are refused with the constructor's own reason otherwise. Each seed also changes one
/// payload byte under a kept digest.
#[test]
fn sim_every_value_a_constructor_refuses_is_refused_on_decode() -> Outcome {
    let (mut accepted, mut refused) = (0_u32, 0_u32);
    for seed in 0..512 {
        let mut rng = Seeded::from_seed(seed);
        let tenant = admitted(TenantId::from_bytes, [u8::try_from(rng.below(250)?)?; 16]);

        let depth = u8::try_from(rng.below(256)?)?;
        let text = forge(&grant(tenant, 0)?, &["delegation_depth"], &depth)?;
        match grant(tenant, depth) {
            Ok(built) => assert_eq!(json::from_str::<Grant>(&text)?, built, "seed {seed}"),
            Err(reason) => assert_refused::<Grant>(&text, &reason.to_string()),
        }

        let bound = u64::try_from(MAX_CAUSAL_PARENTS)?;
        let mut parents = Vec::new();
        for _ in 0..rng.below(bound.saturating_mul(3))? {
            let run = u8::try_from(rng.below(bound.saturating_mul(2))?)?;
            parents.push(CausalRef::new(
                admitted(RunId::from_bytes, [run; 16]),
                EventSequence::FIRST,
            ));
        }

        let plain = command(tenant, Vec::new(), b"work")?;
        let built = command(tenant, parents.clone(), b"work");
        // The digest a correct writer would store beside these citations.
        let stored = match built {
            Ok(ref built) => built.envelope_digest(),
            Err(_) => plain.envelope_digest(),
        };
        let mut cited: Value = json::from_str(&forge(&plain, &["causal_parents"], &parents)?)?;
        *cited
            .get_mut("envelope_digest")
            .ok_or("no envelope digest")? = json::from_str(&json::to_string(&stored)?)?;
        let text = json::to_string(&cited)?;
        match built {
            Ok(built) => {
                accepted = accepted.saturating_add(1);
                assert_eq!(json::from_str::<Command>(&text)?, built, "seed {seed}");
            }
            Err(reason) => {
                refused = refused.saturating_add(1);
                assert_refused::<Command>(&text, &reason.to_string());
            }
        }

        let fact = event(tenant, Vec::new(), b"fact")?;
        let text = forge(&fact, &["causal_parents"], &parents)?;
        match event(tenant, parents, b"fact") {
            Ok(built) => assert_eq!(json::from_str::<Event>(&text)?, built, "seed {seed}"),
            Err(reason) => assert_refused::<Event>(&text, &reason.to_string()),
        }

        let mut payload = *b"sixteen payload!";
        let honest = event(tenant, Vec::new(), &payload)?;
        let at = usize::try_from(rng.below(u64::try_from(payload.len())?)?)?;
        let mask = u8::try_from(rng.below(255)?)?.saturating_add(1);
        let byte = payload.get_mut(at).ok_or("a byte of the payload")?;
        *byte ^= mask;
        let moved = event(tenant, Vec::new(), &payload)?;
        assert_refused::<Event>(
            &forge(&honest, &["payload"], &payload)?,
            &mismatch(
                "event payload",
                honest.payload_digest(),
                moved.payload_digest(),
            ),
        );
    }
    assert!(
        accepted > 50 && refused > 50,
        "both answers were drawn: {accepted} accepted, {refused} refused"
    );
    Ok(())
}

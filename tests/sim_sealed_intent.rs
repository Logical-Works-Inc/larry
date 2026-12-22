//! An effect intent keeps what it was reserved with (larry#483, ADR 0218). Sources: CWE-471
//! (modification of assumed-immutable data) and CWE-639 (authorization bypass through a
//! user-controlled key): a holder that can write `tenant` moves an effect to another tenant.

use std::path::Path;
use std::process::Command;

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The name rustdoc gives every example written on the intent.
const EXAMPLE: &str = "effect::EffectIntent (line ";

/// The compile-fail proof. The suite runs no doctest, so this test runs the two on
/// `EffectIntent`: one writes the tenant and must not compile, and the same setup without
/// the write must compile, so the refusal is the write and nothing else.
///
/// `--workspace` makes cargo unify features as `cargo nextest run --workspace` does, so
/// every library the suite built is fresh. With this crate alone, cargo rebuilt 12 crates
/// under its own feature set: 31 s on toronto, and the suite's last test on Oracle (larry#415).
///
/// The runner describes this package to its tests in `CARGO_PKG_*` and `CARGO_MANIFEST_*`.
/// `ring`'s build script reruns when those change, so a cargo that inherits them rebuilds every
/// crate from `ring` to this one: 117 to 151 s of the hosted suite (larry#1059).
#[test]
fn a_holder_cannot_re_tenant_an_intent() -> Outcome {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let mut nested = Command::new(env!("CARGO"));
    for (name, _) in std::env::vars_os() {
        let told = name.to_string_lossy();
        if told.starts_with("CARGO_PKG_") || told.starts_with("CARGO_MANIFEST_") {
            nested.env_remove(&name);
        }
    }
    let ran = nested
        .args([
            "test",
            "--doc",
            "--locked",
            "--workspace",
            "--manifest-path",
        ])
        .arg(manifest)
        .args(["--", "EffectIntent"])
        .output()?;
    let told = String::from_utf8_lossy(&ran.stdout);
    let why = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "the examples failed:\n{told}\n{why}");
    assert!(
        !why.contains("Compiling "),
        "the nested cargo rebuilt what the suite had built:\n{why}"
    );

    let (refused, built): (Vec<&str>, Vec<&str>) = told
        .lines()
        .filter(|line| line.contains(EXAMPLE) && line.ends_with("... ok"))
        .partition(|line| line.contains(" - compile fail "));
    assert_eq!(refused.len(), 1, "one write is refused:\n{told}\n{why}");
    assert_eq!(built.len(), 1, "one read compiles:\n{told}\n{why}");
    Ok(())
}

use crate::admitted;

mod decoded {
    use std::collections::BTreeSet;
    use std::time::SystemTime;

    use super::admitted::admitted;
    use lgwks_larry::contracts::authority::SecurityEpoch;
    use lgwks_larry::contracts::binding::{
        EffectBinding, EffectTarget, PayloadHasher, ResolvedEffect,
    };
    use lgwks_larry::contracts::effect::{EffectIntent, ReconciliationStrategy};
    use lgwks_larry::contracts::ids::{ContentDigest, EffectId, OperationId, RunId, TenantId};
    use lgwks_std::json::{self, Value};
    use lgwks_std::seeded::Seeded;

    use super::Outcome;

    /// The members of a stored intent. A rename would orphan every journaled record.
    const MEMBERS: [&str; 7] = [
        "admission_epoch",
        "binding",
        "id",
        "operation",
        "run",
        "strategy",
        "tenant",
    ];

    /// A display binding pinned at `revision`.
    fn binding(revision: u64) -> Outcome<EffectBinding> {
        let body = PayloadHasher::start().chunk(b"body")?.finish();
        let target = EffectTarget::new(b"resource", b"", b"to", b"account", body, b"adapter")?;
        Ok(EffectBinding::new(
            ResolvedEffect::new(target, 1, SecurityEpoch::INITIAL),
            ContentDigest::over(&[b"approval"]),
            revision,
            SystemTime::UNIX_EPOCH,
        ))
    }

    /// For 512 seeds an intent answers with what it was built from, decodes to the same value,
    /// and a record edited to another tenant decodes to exactly what the constructor builds for
    /// that tenant, leaving the held intent where it was.
    #[test]
    fn sim_an_intent_keeps_what_it_was_reserved_with() -> Outcome {
        const STRATEGIES: [ReconciliationStrategy; 4] = [
            ReconciliationStrategy::Queryable,
            ReconciliationStrategy::IdempotentRetrySafe,
            ReconciliationStrategy::RequiresHuman,
            ReconciliationStrategy::AlwaysCompensate,
        ];
        let (mut bound, mut unbound) = (0_u32, 0_u32);
        for seed in 0..512 {
            let mut rng = Seeded::from_seed(seed);
            let mut drawn = || -> Outcome<[u8; 16]> {
                Ok([u8::try_from(rng.below(120)?)?.saturating_add(1); 16])
            };
            let id = admitted(EffectId::from_bytes, drawn()?);
            let operation = admitted(OperationId::from_bytes, drawn()?);
            let run = admitted(RunId::from_bytes, drawn()?);
            let held_by = drawn()?;
            let tenant = admitted(TenantId::from_bytes, held_by);
            // Drawn bytes stay below the high bit, so the neighbour is never the holder.
            let neighbour = admitted(TenantId::from_bytes, held_by.map(|byte| byte | 0x80));
            let strategy = *STRATEGIES
                .get(usize::try_from(rng.below(4)?)?)
                .ok_or("a strategy")?;
            let epoch = SecurityEpoch::new(rng.below(u64::MAX)?);
            let shown = match rng.below(2)? {
                0 => None,
                _ => Some(binding(rng.below(1000)?)?),
            };
            let build = |tenant: TenantId| {
                let plain = EffectIntent::new(id, operation, run, tenant, strategy, epoch);
                match shown {
                    Some(shown) => plain.with_binding(shown),
                    None => plain,
                }
            };

            let held = build(tenant);
            assert_eq!(held.id(), id, "seed {seed}");
            assert_eq!(held.operation(), operation, "seed {seed}");
            assert_eq!(held.run(), run, "seed {seed}");
            assert_eq!(held.tenant(), tenant, "seed {seed}");
            assert_eq!(held.strategy(), strategy, "seed {seed}");
            assert_eq!(held.admission_epoch(), epoch, "seed {seed}");
            assert_eq!(held.binding(), shown.as_ref(), "seed {seed}");

            let text = json::to_string(&held)?;
            assert_eq!(json::from_str::<EffectIntent>(&text)?, held, "seed {seed}");
            let mut record: Value = json::from_str(&text)?;
            let object = record.as_object_mut().ok_or("an intent is an object")?;
            let members: BTreeSet<&str> = object.keys().collect();
            assert_eq!(members, BTreeSet::from(MEMBERS), "seed {seed}");

            object.insert("tenant", json::from_str(&json::to_string(&neighbour)?)?);
            let moved: EffectIntent = json::from_str(&json::to_string(&record)?)?;
            assert_eq!(moved, build(neighbour), "seed {seed}");
            assert_ne!(moved, held, "seed {seed}");
            assert_eq!(held.tenant(), tenant, "seed {seed}");

            if shown.is_some() {
                bound = bound.saturating_add(1);
            } else {
                unbound = unbound.saturating_add(1);
                // A record written before intents carried a binding has no such member.
                let mut older: Value = json::from_str(&text)?;
                older
                    .as_object_mut()
                    .ok_or("an intent is an object")?
                    .remove("binding");
                let read: EffectIntent = json::from_str(&json::to_string(&older)?)?;
                assert_eq!(read, held, "seed {seed}");
            }
        }
        assert!(
            bound > 100 && unbound > 100,
            "both shapes were drawn: {bound} bound, {unbound} unbound"
        );
        Ok(())
    }
}

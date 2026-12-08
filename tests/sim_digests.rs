//! Digest framing and domain separation (larry#479). Sources: BLAKE3 specification section 2
//! (context separation) and CWE-345 (insufficient verification of data authenticity): two
//! different part lists, or one preimage under two record kinds, must never share a digest.

use std::str::FromStr;
use std::time::{Duration, SystemTime};

use lgwks_larry::contracts::authority::SecurityEpoch;
use lgwks_larry::contracts::binding::{EffectBinding, EffectTarget, PayloadHasher, ResolvedEffect};
use lgwks_larry::contracts::command::{
    Command, CommandAcceptance, CommandContent, CommandKind, accept,
};
use lgwks_larry::contracts::effect::{TerminalDisposition, TerminalReceipt};
use lgwks_larry::contracts::error::CommandError;
use lgwks_larry::contracts::event::{CausalRef, Event, EventKind, EventSequence};
use lgwks_larry::contracts::ids::{
    CommandId, ContentDigest, DigestKind, OperationId, RunId, TenantId,
};
use lgwks_std::json::serde::Serialize;
use lgwks_std::json::serde::de::DeserializeOwned;
use lgwks_std::seeded::Seeded;

/// What a test returns.
type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Seeds each simulation draws.
const SEEDS: u64 = 512;

/// An identifier whose first byte is `first` and whose last is `last`, read as text.
fn named<T>(first: u8, last: u8) -> Outcome<T>
where
    T: FromStr,
    T::Err: std::error::Error + 'static,
{
    Ok(format!("{first:02x}000000-0000-4000-8000-0000000000{last:02x}").parse()?)
}

/// Up to `most` drawn bytes, at least one.
fn drawn(rng: &mut Seeded, most: u64) -> Outcome<Vec<u8>> {
    let length = rng.below(most)?.saturating_add(1);
    let mut bytes = Vec::new();
    for _ in 0..length {
        bytes.push(u8::try_from(rng.below(256)?)?);
    }
    Ok(bytes)
}

/// For 512 seeds, one drawn text cut at two different places is two part lists with one
/// concatenation. Their digests differ, an added empty part differs too, and each list
/// digests the same twice.
#[test]
fn sim_two_splits_of_one_text_digest_differently() -> Outcome {
    assert_ne!(
        ContentDigest::over(&[b"ab", b"c"]),
        ContentDigest::over(&[b"a", b"bc"])
    );
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let text = drawn(&mut rng, 64)?;
        let ends = u64::try_from(text.len())?.saturating_add(1);
        let first = usize::try_from(rng.below(ends)?)?;
        let step = usize::try_from(rng.below(ends.saturating_sub(1))?)?.saturating_add(1);
        let second = first
            .saturating_add(step)
            .checked_rem(usize::try_from(ends)?)
            .ok_or("a text has at least one cut")?;
        let (left, left_rest) = text
            .split_at_checked(first)
            .ok_or("a cut inside the text")?;
        let (right, right_rest) = text
            .split_at_checked(second)
            .ok_or("a cut inside the text")?;
        let one = ContentDigest::over(&[left, left_rest]);
        assert_ne!(
            one,
            ContentDigest::over(&[right, right_rest]),
            "seed {seed}: cuts {first} and {second}"
        );
        assert_ne!(
            ContentDigest::over(&[&text]),
            ContentDigest::over(&[&text, b""]),
            "seed {seed}: an empty part counts"
        );
        assert_eq!(one, ContentDigest::over(&[left, left_rest]), "seed {seed}");
    }
    Ok(())
}

/// For 512 seeds, one preimage read as a command's content, an event's payload, a command
/// envelope and a caller's own parts gives four digests, never one twice.
#[test]
fn sim_one_preimage_under_two_kinds_differs() -> Outcome {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let payload = drawn(&mut rng, 128)?;
        let tag = CommandKind::Submit.tag();
        assert_eq!(tag, EventKind::CommandAccepted.tag(), "one preimage");
        let content = CommandContent::new(CommandKind::Submit, payload.clone().into());
        let event = Event::new(
            named::<TenantId>(1, 1)?,
            named::<RunId>(2, 2)?,
            EventSequence::FIRST,
            Vec::new(),
            EventKind::CommandAccepted,
            payload.clone().into(),
        )?;
        let caller = ContentDigest::over(&[&[tag], &payload]);
        assert_ne!(content.digest(), event.payload_digest(), "seed {seed}");
        assert_ne!(content.digest(), caller, "seed {seed}");
        assert_ne!(event.payload_digest(), caller, "seed {seed}");

        // An envelope's preimage is the tenant, the parent count and the content digest. A
        // tenant whose first byte is the content tag makes the rest a content payload.
        let tenant = named::<TenantId>(tag, u8::try_from(rng.below(255)?)?.saturating_add(1))?;
        let command = Command::new(named::<CommandId>(3, 3)?, tenant, Vec::new(), content)?;
        let mut preimage = tenant.as_bytes().to_vec();
        preimage.extend_from_slice(&0_u32.to_be_bytes());
        preimage.extend_from_slice(command.content().digest().as_bytes());
        let (_, rest) = preimage
            .split_first()
            .ok_or("an envelope preimage is not empty")?;
        assert_ne!(
            command.envelope_digest(),
            CommandContent::new(CommandKind::Submit, rest.into()).digest(),
            "seed {seed}"
        );
    }
    Ok(())
}

/// BLAKE3 of the parts concatenated: how every digest was computed before larry#479.
fn unframed(parts: &[&[u8]]) -> String {
    lgwks_std::hash::blake3(&parts.concat()).to_hex()
}

/// `record` as it was written before larry#479: each digest of today swapped for its
/// old text.
fn rewritten<T: Serialize>(record: &T, swaps: &[(ContentDigest, &str)]) -> Outcome<String> {
    let mut text = lgwks_std::json::to_string(record)?;
    for &(now, then) in swaps {
        text = text.replace(&now.to_string(), then);
    }
    Ok(text)
}

/// Decodes `old` and checks that it is written back byte for byte.
fn kept<T: Serialize + DeserializeOwned>(old: &str) -> Outcome<T> {
    let decoded: T = lgwks_std::json::from_str(old)?;
    assert_eq!(
        lgwks_std::json::to_string(&decoded)?,
        old,
        "never rewritten"
    );
    Ok(decoded)
}

/// Whether `text` is refused as a `T`.
fn refused<T: DeserializeOwned>(text: &str) -> bool {
    lgwks_std::json::from_str::<T>(text).is_err()
}

/// For 512 seeds, a command, an event and a receipt written before larry#479 (bare hex
/// over concatenated parts) decode, are written back unchanged, and still name their
/// content. Under the other form's mark each is refused.
#[test]
fn sim_a_record_digested_before_framing_still_decodes_unchanged() -> Outcome {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let payload = drawn(&mut rng, 128)?;
        let tenant = named::<TenantId>(1, 1)?;
        let run = named::<RunId>(2, 2)?;
        let tag = CommandKind::Submit.tag();
        let parent = CausalRef::new(run, EventSequence::new(rng.below(9)?));
        let content = CommandContent::new(CommandKind::Submit, payload.clone().into());
        let command = Command::new(named(3, 3)?, tenant, vec![parent], content)?;
        let content_then = unframed(&[&[tag], &payload]);
        let content_bytes = lgwks_std::hash::Digest::from_hex(&content_then)?;
        let envelope_then = unframed(&[
            tenant.as_bytes(),
            &1_u32.to_be_bytes(),
            run.as_bytes(),
            &parent.sequence.value().to_be_bytes(),
            content_bytes.as_bytes(),
        ]);
        let old = rewritten(
            &command,
            &[
                (command.content().digest(), &content_then),
                (command.envelope_digest(), &envelope_then),
            ],
        )?;
        let decoded: Command = kept(&old)?;
        let recorded = decoded.content().digest();
        assert_eq!(recorded.to_string(), content_then, "seed {seed}");
        assert!(command.content().has_digest(recorded), "seed {seed}");
        assert!(decoded.content().has_digest(recorded), "seed {seed}");
        assert!(
            !CommandContent::new(CommandKind::Steer, payload.clone().into()).has_digest(recorded),
            "seed {seed}"
        );
        // One submission, whichever form each side was digested in.
        for (existing, retry) in [(&command, &decoded), (&decoded, &command)] {
            assert_eq!(
                accept(Some(existing), retry)?,
                CommandAcceptance::DuplicateReplay,
                "seed {seed}"
            );
        }
        let marked = old.replace(&envelope_then, &format!("v2:{envelope_then}"));
        assert!(refused::<Command>(&marked), "seed {seed}");
        let unmarked = lgwks_std::json::to_string(&command)?.replace("v2:", "");
        assert!(refused::<Command>(&unmarked), "seed {seed}");

        let event = Event::new(
            tenant,
            run,
            EventSequence::FIRST,
            Vec::new(),
            EventKind::StateTransition,
            payload.clone().into(),
        )?;
        let payload_then = unframed(&[&[EventKind::StateTransition.tag()], &payload]);
        let old = rewritten(&event, &[(event.payload_digest(), &payload_then)])?;
        let decoded: Event = kept(&old)?;
        assert_eq!(
            decoded.payload_digest().to_string(),
            payload_then,
            "seed {seed}"
        );
        let unmarked = lgwks_std::json::to_string(&event)?.replace("v2:", "");
        assert!(refused::<Event>(&unmarked), "seed {seed}");

        let operation = named::<OperationId>(4, 4)?;
        let receipt =
            TerminalReceipt::publish(operation, run, tenant, TerminalDisposition::Succeeded);
        let receipt_then = unframed(&[
            operation.as_bytes(),
            run.as_bytes(),
            tenant.as_bytes(),
            &[TerminalDisposition::Succeeded.tag()],
        ]);
        let old = rewritten(&receipt, &[(receipt.digest(), &receipt_then)])?;
        let decoded: TerminalReceipt = kept(&old)?;
        assert_eq!(decoded.digest().to_string(), receipt_then, "seed {seed}");
        let unmarked = lgwks_std::json::to_string(&receipt)?.replace("v2:", "");
        assert!(refused::<TerminalReceipt>(&unmarked), "seed {seed}");
    }
    Ok(())
}

/// For 512 seeds, the field, resolved and display digests of an effect binding are the bare
/// BLAKE3 of their concatenated parts, as before larry#479, so a journaled bound intent
/// decodes unchanged and keeps its effect key.
#[test]
fn sim_a_bound_effect_keeps_the_bytes_it_was_journaled_with() -> Outcome {
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let bytes = drawn(&mut rng, 64)?;
        let payload = PayloadHasher::start().chunk(&bytes)?.finish();
        let target = EffectTarget::new(&bytes, &[], &bytes, &[], payload, &[])?;
        let held: [&[u8]; 6] = [&bytes, &[], &bytes, &[], &bytes, &[]];
        let mut parts = b"larry/e65/resolved/v1\0".to_vec();
        for ((index, part), field) in (0_u8..).zip(held).zip(target.fields()) {
            let then = unframed(&[b"larry/e65/field/v1\0", &[index], part]);
            assert_eq!(field.to_string(), then, "seed {seed}: field {index}");
            parts.extend_from_slice(field.as_bytes());
        }
        let schema = rng.below(1_000)?;
        let policy = rng.below(1_000)?;
        parts.extend_from_slice(&schema.to_be_bytes());
        parts.extend_from_slice(&policy.to_be_bytes());
        let resolved = ResolvedEffect::new(target, schema, SecurityEpoch::new(policy));
        assert_eq!(
            resolved.digest().to_string(),
            unframed(&[&parts]),
            "seed {seed}"
        );

        let approval: ContentDigest =
            lgwks_std::json::from_str(&format!("\"{}\"", unframed(&[&bytes])))?;
        let revision = rng.below(1_000)?;
        let lasts = Duration::from_secs(rng.below(1_000_000)?);
        let until = SystemTime::UNIX_EPOCH
            .checked_add(lasts)
            .ok_or("an expiry in range")?;
        let binding = EffectBinding::new(resolved, approval, revision, until);
        let shown = unframed(&[
            b"larry/e65/display/v1\0",
            resolved.digest().as_bytes(),
            approval.as_bytes(),
            &revision.to_be_bytes(),
            &[0],
            &lasts.as_nanos().to_be_bytes(),
        ]);
        assert_eq!(binding.digest().to_string(), shown, "seed {seed}");
        let stored = lgwks_std::json::to_string(&binding)?;
        assert!(!stored.contains("v2:"), "seed {seed}");
        assert_eq!(kept::<EffectBinding>(&stored)?, binding, "seed {seed}");
    }
    Ok(())
}

/// Every kind is its own domain, a framed digest is written `v2:` and read back as
/// itself, and one command identity retried with only its kind changed is a conflict.
#[test]
fn every_kind_is_its_own_domain_and_a_changed_kind_is_a_conflict() -> Outcome {
    let kinds = [
        DigestKind::Parts,
        DigestKind::CommandContent,
        DigestKind::CommandEnvelope,
        DigestKind::EventPayload,
        DigestKind::TerminalReceipt,
        DigestKind::ConsumerOrigin,
        DigestKind::ConsumerPrefix,
        DigestKind::ConsumerEntry,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for kind in kinds {
        let digest = ContentDigest::of(kind, &[b"one preimage"]);
        assert!(seen.insert(*digest.as_bytes()), "{kind:?} shares a domain");
        let text = digest.to_string();
        assert_eq!(text, format!("v2:{}", digest.to_hex()));
        let read: ContentDigest = lgwks_std::json::from_str(&format!("\"{text}\""))?;
        assert_eq!(read, digest);
    }
    let id = named::<CommandId>(3, 3)?;
    let command = |kind: CommandKind| -> Outcome<Command> {
        let content = CommandContent::new(kind, b"same".to_vec().into());
        Ok(Command::new(id, named(1, 1)?, Vec::new(), content)?)
    };
    assert!(matches!(
        accept(
            Some(&command(CommandKind::Submit)?),
            &command(CommandKind::Steer)?
        ),
        Err(CommandError::ConflictingRetry { .. })
    ));
    Ok(())
}

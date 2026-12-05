//! What one journal record holds: an entry's parts and never its digests, so
//! replay derives them again through `Command::new` and `Event::new` (E55).
//!
//! A record body is [`FRAMED`], the length of its parts as four little-endian
//! bytes, the parts as JSON and then the payload as it is, so a payload costs
//! its own length (larry#493). A body written before that frame is the parts
//! with the payload among them as a number array; it decodes as before. What a
//! rewrite keeps has no payload and stays JSON.

use crate::contracts::command::{Command, CommandContent, CommandKind};
use crate::contracts::event::{CausalRef, Event, EventKind, EventSequence};
use crate::contracts::ids::{CommandId, RunId, TenantId, WorkerId};
use lgwks_std::json::serde::de::Error as _;
use lgwks_std::json::serde::{Deserialize, Serialize};

use super::JournalEntry;
use crate::runtime::error::RuntimeError;
use crate::runtime::journal::retired::Kept;

/// The first byte of a framed body. An older body is a JSON object, so none of
/// them starts with it.
const FRAMED: u8 = 2;

/// An entry's parts other than its payload, borrowed from the entry.
#[derive(Serialize)]
#[serde(crate = "lgwks_std::json::serde")]
pub(super) enum Written<'a> {
    /// An accepted command, without its envelope digest.
    Command {
        /// The caller-retained identity.
        id: CommandId,
        /// The envelope's tenant.
        tenant: TenantId,
        /// The canonical causal citations.
        parents: &'a [CausalRef],
        /// The command's action.
        kind: CommandKind,
        /// Who the host authenticated for it (larry#486).
        #[serde(skip_serializing_if = "Option::is_none")]
        principal: Option<WorkerId>,
    },
    /// A recorded event, without its payload digest.
    Event {
        /// The tenant owning the fact.
        tenant: TenantId,
        /// The run whose log holds it.
        run: RunId,
        /// Its gap-free position in the run.
        sequence: EventSequence,
        /// The canonical causal citations.
        parents: &'a [CausalRef],
        /// The closed vocabulary discriminator.
        kind: EventKind,
    },
    /// What a rewrite keeps of the history it dropped.
    Kept(&'a Kept),
}

/// The same parts read back, owned, before the contract constructors validate
/// them again.
#[derive(Deserialize)]
#[serde(crate = "lgwks_std::json::serde")]
enum Stored {
    /// An accepted command.
    Command {
        /// The caller-retained identity.
        id: CommandId,
        /// The envelope's tenant.
        tenant: TenantId,
        /// The causal citations, canonicalized again on rebuild.
        parents: Vec<CausalRef>,
        /// The command's action.
        kind: CommandKind,
        /// The payload of a body from before the frame.
        #[serde(default)]
        payload: Option<Vec<u8>>,
        /// Who the host authenticated for it; absent on a command without one.
        #[serde(default)]
        principal: Option<WorkerId>,
    },
    /// A recorded event.
    Event {
        /// The tenant owning the fact.
        tenant: TenantId,
        /// The run whose log holds it.
        run: RunId,
        /// Its position, validated against the run's log on replay.
        sequence: EventSequence,
        /// The causal citations, canonicalized again on rebuild.
        parents: Vec<CausalRef>,
        /// The closed vocabulary discriminator.
        kind: EventKind,
        /// The payload of a body from before the frame.
        #[serde(default)]
        payload: Option<Vec<u8>>,
    },
    /// What a rewrite kept of the history it dropped.
    Kept(Kept),
}

/// One record as the file holds it.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::runtime::journal) enum Held {
    /// An entry, with the principal recorded beside a command.
    Entry(JournalEntry, Option<WorkerId>),
    /// What a rewrite kept of the history it dropped.
    Kept(Kept),
}

/// A body this module neither writes nor wrote.
fn malformed(cause: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Codec(lgwks_std::json::Error::custom(cause))
}

/// The framed body of `entry`, a command's naming `principal`.
pub(super) fn encode(
    entry: &JournalEntry,
    principal: Option<WorkerId>,
) -> Result<Vec<u8>, RuntimeError> {
    let (written, payload) = match *entry {
        JournalEntry::Command(ref command) => (
            Written::Command {
                id: command.id(),
                tenant: command.tenant(),
                parents: command.causal_parents(),
                kind: command.content().kind(),
                principal,
            },
            command.content().payload(),
        ),
        JournalEntry::Event(ref event) => (
            Written::Event {
                tenant: event.tenant(),
                run: event.run(),
                sequence: event.sequence(),
                parents: event.causal_parents(),
                kind: event.kind(),
            },
            event.payload(),
        ),
    };
    let parts = lgwks_std::json::to_vec(&written)?;
    let length = u32::try_from(parts.len()).map_err(malformed)?;
    Ok([&[FRAMED][..], &length.to_le_bytes(), &parts, payload].concat())
}

/// The parts of `body` and the payload framed after them, `None` for a body
/// from before the frame.
fn unframed(body: &[u8]) -> Result<(&[u8], Option<&[u8]>), RuntimeError> {
    let Some((&FRAMED, rest)) = body.split_first() else {
        return Ok((body, None));
    };
    let (length, rest) = rest.split_first_chunk::<4>().ok_or_else(cut_short)?;
    let length = usize::try_from(u32::from_le_bytes(*length)).map_err(malformed)?;
    let (parts, payload) = rest.split_at_checked(length).ok_or_else(cut_short)?;
    Ok((parts, Some(payload)))
}

/// A framed body whose length reaches past its end.
fn cut_short() -> RuntimeError {
    malformed("a framed record ends inside its parts")
}

/// The one payload of an entry: among its parts or framed after them.
fn once(among: Option<Vec<u8>>, after: Option<&[u8]>) -> Result<Box<[u8]>, RuntimeError> {
    match (among, after) {
        (Some(payload), None) => Ok(payload.into_boxed_slice()),
        (None, Some(payload)) => Ok(Box::from(payload)),
        (Some(_), Some(_)) | (None, None) => Err(malformed("a record holds its payload once")),
    }
}

/// What `body` holds, an entry rebuilt through the contract constructors.
pub(super) fn decode(body: &[u8]) -> Result<Held, RuntimeError> {
    let (parts, framed) = unframed(body)?;
    let stored: Stored = lgwks_std::json::from_slice(parts)?;
    Ok(match (stored, framed) {
        (Stored::Kept(_), after) if after.is_some() => {
            return Err(malformed("what a rewrite keeps is not framed"));
        }
        (Stored::Kept(kept), _) => Held::Kept(kept),
        (
            Stored::Command {
                id,
                tenant,
                parents,
                kind,
                payload,
                principal,
            },
            after,
        ) => {
            let content = CommandContent::new(kind, once(payload, after)?);
            let command = Command::new(id, tenant, parents, content)?;
            Held::Entry(JournalEntry::Command(command), principal)
        }
        (
            Stored::Event {
                tenant,
                run,
                sequence,
                parents,
                kind,
                payload,
            },
            after,
        ) => {
            let event = Event::new(tenant, run, sequence, parents, kind, once(payload, after)?)?;
            Held::Entry(JournalEntry::Event(event), None)
        }
    })
}

#[cfg(test)]
mod tests {
    use crate::contracts::command::{Command, CommandContent, CommandKind};
    use crate::contracts::event::{Event, EventKind, EventSequence};
    use crate::contracts::ids::{CommandId, RunId, TenantId, WorkerId};

    use super::{FRAMED, Held, decode, encode};
    use crate::admitted::admitted;
    use crate::runtime::error::RuntimeError;
    use crate::runtime::journal::JournalEntry;

    /// Fallible test outcome.
    type Outcome = Result<(), Box<dyn std::error::Error>>;

    /// A submit command under identities `seed` derives, holding `payload`.
    fn submit(seed: u8, payload: &[u8]) -> Result<JournalEntry, RuntimeError> {
        Ok(JournalEntry::Command(Command::new(
            admitted(CommandId::from_bytes, [seed.saturating_add(2); 16]),
            admitted(TenantId::from_bytes, [seed.saturating_add(1); 16]),
            Vec::new(),
            CommandContent::new(CommandKind::Submit, Box::from(payload)),
        )?))
    }

    /// An accepted event of the run `seed` derives, at `sequence`, holding `payload`.
    fn accepted(seed: u8, sequence: u64, payload: &[u8]) -> Result<JournalEntry, RuntimeError> {
        Ok(JournalEntry::Event(Event::new(
            admitted(TenantId::from_bytes, [seed.saturating_add(1); 16]),
            admitted(RunId::from_bytes, [seed.saturating_add(3); 16]),
            EventSequence::new(sequence),
            Vec::new(),
            EventKind::CommandAccepted,
            Box::from(payload),
        )?))
    }

    /// Every entry rebuilds from its record whatever bytes its payload holds,
    /// and the record is the payload as it is and at most 512 bytes more
    /// (larry#493).
    #[test]
    fn sim_every_entry_round_trips_through_its_record_for_every_seed() -> Outcome {
        for seed in 0_u8..64 {
            let length = usize::from(seed).saturating_mul(517);
            let payload: Vec<u8> = (0_u8..=u8::MAX)
                .cycle()
                .map(|byte| byte.wrapping_mul(31) ^ seed)
                .take(length)
                .collect();
            for entry in [
                submit(seed, &payload)?,
                accepted(seed, u64::from(seed), &payload)?,
            ] {
                let principal = matches!(entry, JournalEntry::Command(_) if seed % 2 == 1)
                    .then(|| admitted(WorkerId::from_bytes, [seed; 16]));
                let record = encode(&entry, principal)?;
                assert!(record.ends_with(&payload), "seed {seed}: held as it is");
                assert!(
                    record.len() <= length.saturating_add(512),
                    "seed {seed}: {} bytes",
                    record.len()
                );
                assert_eq!(
                    decode(&record)?,
                    Held::Entry(entry, principal),
                    "seed {seed}: the record rebuilds the entry"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_record_carries_no_digest_and_a_tampered_part_rederives_another() -> Outcome {
        let command = submit(9, b"nine")?;
        for entry in [&command, &accepted(9, 9, b"nine")?] {
            let record = encode(entry, None)?;
            assert!(
                !record.windows(6).any(|window| window == b"digest"),
                "no digest is written"
            );
        }
        let mut tampered = encode(&command, None)?;
        *tampered.last_mut().ok_or("the payload is in the record")? ^= 1;
        let JournalEntry::Command(ref original) = command else {
            return Err("submit builds a command".into());
        };
        let Held::Entry(JournalEntry::Command(back), None) = decode(&tampered)? else {
            return Err("a command record rebuilds a command".into());
        };
        assert_ne!(
            back.envelope_digest(),
            original.envelope_digest(),
            "the digest follows the bytes on disk, never a stored claim"
        );
        Ok(())
    }

    /// The bodies the build before the frame wrote, byte for byte, still
    /// rebuild what they held (larry#493).
    #[test]
    fn a_record_from_before_the_frame_rebuilds_its_entry() -> Outcome {
        let before = [
            (
                r#"{"Command":{"id":"02020202-0202-0202-0202-020202020202","tenant":"01010101-0101-0101-0101-010101010101","parents":[],"kind":"Submit","payload":[111,108,100]}}"#,
                submit(0, b"old")?,
            ),
            (
                r#"{"Event":{"tenant":"01010101-0101-0101-0101-010101010101","run":"03030303-0303-0303-0303-030303030303","sequence":1,"parents":[],"kind":"CommandAccepted","payload":[7,7,7]}}"#,
                accepted(0, 1, &[7, 7, 7])?,
            ),
        ];
        for (body, entry) in before {
            let command = matches!(entry, JournalEntry::Command(_));
            let held = decode(body.as_bytes())?;
            assert_eq!(held, Held::Entry(entry, None), "command {command}: {body}");
        }
        Ok(())
    }

    /// `parts` framed ahead of `payload`.
    fn framed(parts: &str, payload: &[u8]) -> Result<Vec<u8>, std::num::TryFromIntError> {
        let length = u32::try_from(parts.len())?.to_le_bytes();
        Ok([&[FRAMED][..], &length, parts.as_bytes(), payload].concat())
    }

    /// What a rewrite keeps is read as the JSON it is, with nothing framed.
    #[test]
    fn what_a_rewrite_keeps_is_read_unframed() -> Outcome {
        let held = decode(br#"{"Kept":{"Issued":1}}"#)?;
        assert!(matches!(held, Held::Kept(_)), "{held:?}");
        Ok(())
    }

    #[test]
    fn malformed_records_are_typed_codec_refusals() -> Outcome {
        let whole = encode(&submit(4, b"four")?, None)?;
        let parts = whole
            .get(5..whole.len().saturating_sub(4))
            .ok_or("the parts of a record")?;
        let parts = std::str::from_utf8(parts)?;
        let among = parts.replacen("\"kind\"", "\"payload\":[1],\"kind\"", 1);
        assert_ne!(among, parts, "the fixture adds a second payload");
        for bytes in [
            Vec::new(),
            b"{".to_vec(),
            b"{\"Command\":{}}".to_vec(),
            b"{\"Other\":{}}".to_vec(),
            b"[1,2]".to_vec(),
            // No payload, among the parts or after them.
            parts.as_bytes().to_vec(),
            // A payload both among the parts and after them.
            framed(&among, b"four")?,
            // What a rewrite keeps is never framed.
            framed("{\"Kept\":{\"Issued\":1}}", b"")?,
            vec![FRAMED],
            vec![FRAMED, 1, 0, 0],
            vec![FRAMED, 255, 255, 255, 255, b'{'],
            whole
                .get(..parts.len())
                .ok_or("a record cut inside its parts")?
                .to_vec(),
        ] {
            assert!(
                matches!(decode(&bytes), Err(RuntimeError::Codec(_))),
                "{bytes:?} is a codec refusal"
            );
        }
        Ok(())
    }
}

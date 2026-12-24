//! The identities one run derives (larry#182 defect 3): the state directory's
//! tenant, the run, operation, command and worker ids of one task, and the run id
//! itself.
//!
//! Source: RFC 9562 section 5.7 (a version 7 UUID carries a 48-bit millisecond
//! stamp, a 12-bit counter and 62 bits of OS entropy), section 5.8 (version 8 is
//! the version of a value an application derives by its own rule) and
//! draft-ietf-httpapi-idempotency-key-header-07 section 2 (the client's key is
//! what lets a server recognize a retry). Requirement proved: a run id never
//! repeats across processes, and a task that names an idempotency key maps to the
//! one run id its retry names, so the runtime reports the retry as a duplicate.
//!
//! A run id carries no process id: the scheme this replaces hashed the task's
//! BLAKE3 prefix with `std::process::id()` and a per-process counter, so a retry
//! got new ids and the duplicate rule never fired, and a fixed pid in a container
//! could mint the id of a killed earlier run (larry#182 defect 3).

use std::path::Path;

use crate::contracts::error::IdError;
use crate::contracts::ids::{CommandId, OperationId, RunId, TenantId, WorkerId, WorkspaceId};

use super::ExecError;
use super::Task;
use super::digest_hex;

/// The domain tags separating every identity from every other, so no two
/// derivations collide and none collides with another repository's.
/// The state directory's tenant.
const TENANT_TAG: &[u8] = b"larry/executor/tenant/v1\0";
/// The run's.
const RUN_TAG: &[u8] = b"larry/executor/run/v1\0";
/// The operation's.
const OPERATION_TAG: &[u8] = b"larry/executor/operation/v1\0";
/// The command's.
const COMMAND_TAG: &[u8] = b"larry/executor/command/v1\0";
/// The worker's.
const WORKER_TAG: &[u8] = b"larry/executor/worker/v1\0";
/// The keyed run id's.
const KEY_TAG: &[u8] = b"larry/executor/idempotency/v1\0";
/// The workspace's.
const WORKSPACE_TAG: &[u8] = b"larry/executor/workspace/v1\0";

/// The first 16 bytes of the BLAKE3 digest over `parts`: the bytes a stable,
/// reproducible identity is built from (as `digest_hex` hashes).
fn identity16(parts: &[&[u8]]) -> [u8; 16] {
    let mut hasher = lgwks_std::hash::Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    match hasher.finalize().as_bytes().first_chunk::<16>() {
        Some(chunk) => *chunk,
        None => [0_u8; 16],
    }
}

/// The longest tenant name `LARRY_TENANT` may carry: the edge's own bound, so an
/// executor tenant and a serve tenant never disagree about a name (larry#211).
const MAX_TENANT_NAME: usize = 64;

/// Refuses a tenant name that spells the nil or max UUID: a name is what a
/// person types for a tenant, so that text names nobody, as the id type itself
/// rules (larry#480). A name that is not UUID text at all is the usual name.
///
/// # Errors
///
/// The id type's own refusal of the UUID the name spells.
pub(crate) fn admit_name(name: &str) -> Result<(), IdError> {
    match name.parse::<TenantId>() {
        Ok(_) | Err(IdError::Parse(_)) => Ok(()),
        Err(cause) => Err(cause),
    }
}

/// The tenant the executor runs as: validated like the edge validates it, then derived
/// from the name alone, so a named tenant never depends on a path and survives
/// every move of the state directory (larry#211).
///
/// # Errors
///
/// [`ExecError::BadTenant`] when the name is empty, too long or carries a byte
/// outside ascii letters, digits, `_` and `-`, and
/// [`ExecError::ReservedTenant`] when it spells the nil or max UUID.
pub(crate) fn named_tenant(name: &str) -> Result<TenantId, ExecError> {
    let valid = (1..=MAX_TENANT_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !valid {
        return Err(ExecError::BadTenant {
            value: name.to_owned(),
        });
    }
    admit_name(name).map_err(|cause| ExecError::ReservedTenant { cause })?;
    TenantId::from_bytes(identity16(&[TENANT_TAG, name.as_bytes()])).map_err(ExecError::Identifier)
}

/// The tenant rows an old binary filed under its path-derived tenant: the
/// legacy spelling's hash, used only to locate those rows for the one-time
/// rename onto the stored tenant. Never an identity (larry#211).
pub(super) fn legacy_tenant_of(state: &Path) -> Result<TenantId, ExecError> {
    TenantId::from_bytes(identity16(&[
        TENANT_TAG,
        state.as_os_str().as_encoded_bytes(),
    ]))
    .map_err(ExecError::Identifier)
}

/// The worker id the runs of one tenant are held by: derived from the stored
/// tenant, so one directory holds one worker whatever the spelling, and two
/// hosts never share one by spelling alone (larry#211).
pub(super) fn worker_of(tenant: &TenantId) -> Result<WorkerId, ExecError> {
    WorkerId::from_bytes(identity16(&[WORKER_TAG, tenant.as_bytes()]))
        .map_err(ExecError::Identifier)
}

/// The run, operation and command ids one task id names.
pub(super) fn ids_of(task_id: &str) -> Result<(RunId, OperationId, CommandId), ExecError> {
    let bytes = task_id.as_bytes();
    Ok((
        RunId::from_bytes(identity16(&[RUN_TAG, bytes])).map_err(ExecError::Identifier)?,
        OperationId::from_bytes(identity16(&[OPERATION_TAG, bytes]))
            .map_err(ExecError::Identifier)?,
        CommandId::from_bytes(identity16(&[COMMAND_TAG, bytes])).map_err(ExecError::Identifier)?,
    ))
}

/// The workspace id of one tenant's hosted work surface: derived from the tenant like
/// the worker id, so one tenant names one workspace whatever the state directory's path
/// (larry#211). Until Moo issues claim ids (Track 2), this one id is the scope Larry's
/// surfaces serve, and its rows are the tenant's live tasks (larry#484, ADR 0258).
pub(super) fn workspace_of(tenant: &TenantId) -> Result<WorkspaceId, ExecError> {
    WorkspaceId::from_bytes(identity16(&[WORKSPACE_TAG, tenant.as_bytes()]))
        .map_err(ExecError::Identifier)
}

/// The process's run-id generator: one, so the ids strictly increase within a process
/// (`sim_fresh_run_ids_never_repeat_or_go_backwards_for_every_seed`).
static RUN_IDS: lgwks_std::id::V7Generator = lgwks_std::id::V7Generator::new();

/// The one identity of a run that carries no process id at all: a UUID version 7
/// (RFC 9562 section 5.7), so a value never repeats across processes, a fixed
/// process id in a container cannot mint a killed run's id, and the text is the
/// canonical 36-byte hyphenated form on every target.
///
/// # Errors
///
/// [`ExecError::Id`] when the wall clock or the OS entropy refuses; nothing is
/// substituted for a missing value.
pub(super) fn fresh_id() -> Result<String, ExecError> {
    RUN_IDS
        .new_v7()
        .map(|id| id.to_string())
        .map_err(ExecError::Id)
}

/// `bytes` as a version 8 UUID (RFC 9562 section 5.8), the version of a value an
/// application derives by its own rule: the version nibble and the variant bits are
/// set and the other 122 bits are the digest's (larry#497).
fn version_eight(mut bytes: [u8; 16]) -> lgwks_std::id::Uuid {
    let &mut [_, _, _, _, _, _, ref mut version, _, ref mut variant, ..] = &mut bytes;
    *version = (*version & 0x0f) | 0x80;
    *variant = (*variant & 0x3f) | 0x80;
    lgwks_std::id::Uuid::from(bytes)
}

/// The run id of one task under one tenant.
///
/// A task that names no idempotency key is a fresh version 7 identifier, so two
/// deliberate runs of one task are two runs. A task that names one is a version 8
/// identifier derived from the task digest, that key and the tenant, so a client
/// retry of the same document maps to the same run id and the runtime reports it
/// as a duplicate instead of running the task again (larry#182 defect 3).
///
/// An earlier build filed a keyed run under the digest with no version bits.
/// `stands` says whether the state directory still holds a record or evidence
/// under that id; while it does, the retry keeps it, so an upgrade never runs a
/// keyed body twice (larry#497).
///
/// # Errors
///
/// [`ExecError::Id`] when the OS entropy or the clock refuses a fresh identifier,
/// and `stands`'s own when it cannot read.
pub(super) fn run_id(
    task: &Task,
    tenant: &TenantId,
    stands: impl FnOnce(&str) -> Result<bool, ExecError>,
) -> Result<String, ExecError> {
    let Some(key) = task.idempotency_key() else {
        return fresh_id();
    };
    let digest = digest_hex(task.bytes());
    let derived = identity16(&[
        KEY_TAG,
        tenant.as_bytes(),
        digest.as_bytes(),
        key.as_bytes(),
    ]);
    let unversioned = lgwks_std::id::Uuid::from(derived).to_string();
    if stands(&unversioned)? {
        return Ok(unversioned);
    }
    Ok(version_eight(derived).to_string())
}

/// Seeded adversarial simulations of the identity rules (larry#182 defect 3).
#[cfg(test)]
#[path = "sim_identity.rs"]
mod sim;

/// Seeded simulations of the identity rules: every fresh run id is the estate's
/// canonical version 7 value, and a keyed id is one function of its three parts.
#[cfg(test)]
mod tests {
    use lgwks_std::id::Uuid;

    use super::{KEY_TAG, fresh_id, identity16, named_tenant};

    /// [`super::run_id`] in a state directory no earlier build wrote.
    fn run_id(task: &super::Task, tenant: &super::TenantId) -> Result<String, super::ExecError> {
        super::run_id(task, tenant, |_| Ok(false))
    }

    /// A task document over `repo` whose acceptance is `acceptance`, under `key`
    /// when it is given.
    fn document(
        repo: &str,
        key: Option<&str>,
        acceptance: &str,
    ) -> Result<super::Task, Box<dyn std::error::Error>> {
        let mut rendered = lgwks_std::json::json!({
            "repo": crate::executor::sim_tree::rooted(repo),
            "base": "HEAD",
            "acceptance": lgwks_std::json::from_str::<lgwks_std::json::Value>(acceptance)?,
        });
        if let Some(text) = key
            && let Some(object) = rendered.as_object_mut()
        {
            object.insert(
                String::from("idempotency_key"),
                lgwks_std::json::Value::String(text.into()),
            );
        }
        Ok(super::Task::parse(rendered.to_string().as_bytes())?)
    }

    /// Two starts that see one process id never mint one run id twice: the fresh
    /// identifiers of one process are strictly increasing and distinct, a keyed
    /// id is pinned by its parts alone, another tenant never mints it, and a
    /// different key or content is a different request (larry#182 defect 3).
    #[test]
    fn sim_two_starts_that_see_one_process_id_mint_different_run_ids()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut previous: Option<Uuid> = None;
        let mut drawn = Vec::with_capacity(256);
        for _ in 0..256 {
            let id = fresh_id()?;
            let parsed = Uuid::parse(&id)?;
            assert_eq!(
                parsed.version(),
                Some(7),
                "a run id is the estate's canonical version 7 value: {id}"
            );
            assert_eq!(id.len(), 36, "the canonical text is 36 bytes: {id}");
            if let Some(ref last) = previous {
                assert!(
                    *last < parsed,
                    "one process's run ids strictly increase: {last} then {parsed}"
                );
            }
            previous = Some(parsed);
            drawn.push(id);
        }
        let distinct = drawn.iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            distinct.len(),
            drawn.len(),
            "no two of 256 fresh run ids repeat"
        );

        // One keyed document under one key in one tenant is one run id,
        // whatever the process that asks.
        let tenant = named_tenant("state-a")?;
        let task = document("/tmp/a", Some("retry-a"), "[[\"true\"]]")?;
        let first = run_id(&task, &tenant)?;
        assert_eq!(
            first,
            run_id(&task, &tenant)?,
            "one keyed request maps to one run id"
        );

        // Another tenant never mints that id.
        let other = named_tenant("other-state")?;
        assert_ne!(
            first,
            run_id(&task, &other)?,
            "two tenants never share a keyed run id"
        );

        // A different key, and the same key over different content, are
        // different requests.
        let rekeyed = document("/tmp/a", Some("retry-b"), "[[\"true\"]]")?;
        assert_ne!(
            first,
            run_id(&rekeyed, &tenant)?,
            "a different key is a different request"
        );
        let recontented = document("/tmp/b", Some("retry-a"), "[[\"true\"]]")?;
        assert_ne!(
            first,
            run_id(&recontented, &tenant)?,
            "one key over different content is a different request"
        );

        // A document with no key is a fresh run every time.
        let unkeyed = document("/tmp/a", None, "[[\"true\"]]")?;
        assert_ne!(
            run_id(&unkeyed, &tenant)?,
            run_id(&unkeyed, &tenant)?,
            "two unkeyed submissions are two runs"
        );
        Ok(())
    }

    /// A tenant name follows the edge's rule at both bounds, and two names never
    /// share a tenant (larry#211).
    #[test]
    fn a_tenant_name_follows_the_edge_rule() -> Result<(), Box<dyn std::error::Error>> {
        assert!(named_tenant("alpha-1_B").is_ok(), "dashes and bars pass");
        for name in ["", "a".repeat(65).as_str(), "a.b", "a b", "ü"] {
            assert!(
                named_tenant(name).is_err(),
                "{name:?} is refused before anything is derived"
            );
        }
        assert_ne!(
            named_tenant("alpha")?,
            named_tenant("beta")?,
            "two names never share a tenant"
        );
        Ok(())
    }

    /// The keyed derivation reads its parts in one order and no other: swapping
    /// the tenant and the key changes the value.
    #[test]
    fn a_keyed_id_is_one_function_of_its_parts() -> Result<(), Box<dyn std::error::Error>> {
        let task = document("/tmp/a", Some("abc"), "[[\"true\"]]")?;
        let digest = super::digest_hex(task.bytes());
        let tenant = [3_u8; 16];
        let forward = identity16(&[KEY_TAG, &tenant, digest.as_bytes(), b"abc"]);
        let swapped = identity16(&[KEY_TAG, b"abc", digest.as_bytes(), &tenant]);
        assert_ne!(forward, swapped, "the parts are not interchangeable");
        Ok(())
    }
}

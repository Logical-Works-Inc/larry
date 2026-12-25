//! The tenant-name rule and the key surface of `larry serve`: `serve key` mints and
//! `serve revoke` deletes a tenant's key digest in the state directory's store
//! (larry#89, ADR 0022). A key is shown once, stored only as its digest, and a store at
//! the key cap admits no new tenant (larry#210, ADR 0040).

use crate::executor::{admit_name, state_ledger};

use super::ServeError;

/// A tenant name is 1..=64 bytes, as the edge reads it.
pub(super) const MAX_TENANT_BYTES: usize = 64;

/// The mark every issued key starts with, so a leaked one is recognisable.
pub(super) const KEY_PREFIX: &str = "lk_";

/// Random bytes in a key: 256 bits.
const KEY_BYTES: usize = 32;

/// Tenants with a key: the edge's own tenant ceiling.
pub(super) const MAX_TENANT_KEYS: u32 = 65_536;

/// Whether `name` is a tenant name the edge reads.
pub(super) fn is_tenant(name: &str) -> bool {
    (1..=MAX_TENANT_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Refuses a tenant name the edge would refuse, before any store is touched.
pub(super) fn check_tenant(name: &str) -> Result<(), ServeError> {
    if is_tenant(name) {
        Ok(())
    } else {
        Err(ServeError::BadTenant {
            value: String::from(name),
        })
    }
}

/// `larry serve key <tenant>`: draw a key for `tenant`, store its digest in the
/// state directory and return the key, which is never stored or shown again.
///
/// # Errors
///
/// [`ServeError::BadTenant`] for a name the edge would refuse,
/// [`ServeError::ReservedTenant`] for one that spells the nil or max UUID,
/// [`ServeError::Entropy`] when the OS has none, [`ServeError::KeysFull`] for a
/// new tenant when the store holds 65,536 keys (a rotation still
/// succeeds), and [`ServeError::Store`] when the store fails.
pub fn issue_key(
    read: impl Fn(&str) -> Option<String>,
    tenant: &str,
) -> Result<String, ServeError> {
    check_tenant(tenant)?;
    // Not part of `check_tenant`: a revoke must still remove a key an older
    // build stored under such a name.
    admit_name(tenant).map_err(|cause| ServeError::ReservedTenant { cause })?;
    let secret = lgwks_std::random::bytes::<KEY_BYTES>().map_err(ServeError::Entropy)?;
    let key = format!("{KEY_PREFIX}{}", lgwks_std::hex::encode(secret));
    let digest = lgwks_std::hash::blake3(key.as_bytes()).to_hex();
    let written = state_ledger(&read)
        .and_then(|ledger| ledger.set_tenant_key(tenant, &digest, MAX_TENANT_KEYS))
        .map_err(ServeError::Store)?;
    if !written {
        return Err(ServeError::KeysFull {
            cap: MAX_TENANT_KEYS,
        });
    }
    Ok(key)
}

/// `larry serve revoke <tenant>`: delete the tenant's key digest from the state
/// directory's store. A running host refuses the key from its next SIGHUP, on Windows from its
/// next look at the store, and a stopped one at its next start.
///
/// # Errors
///
/// [`ServeError::BadTenant`] for a name the edge would refuse,
/// [`ServeError::NoKey`] when the tenant holds no key, and [`ServeError::Store`]
/// when the store fails.
pub fn revoke_key(read: impl Fn(&str) -> Option<String>, tenant: &str) -> Result<(), ServeError> {
    check_tenant(tenant)?;
    let removed = state_ledger(&read)
        .and_then(|ledger| ledger.remove_tenant_key(tenant))
        .map_err(ServeError::Store)?;
    if removed {
        Ok(())
    } else {
        Err(ServeError::NoKey {
            tenant: String::from(tenant),
        })
    }
}

#[cfg(test)]
#[path = "sim_keys.rs"]
mod sim;

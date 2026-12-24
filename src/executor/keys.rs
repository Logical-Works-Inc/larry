//! The operator's key surface: provisioning a tenant's ledger, reading the
//! active receipt key without minting one, trusting a key, verifying a sealed
//! report and rotating a key. This is the second job beside the run path in
//! `super`: those functions authorize and execute tasks, while these hand the
//! operator the keys the reports seal under, read-only unless the run path
//! itself seals (larry#211).

use std::path::Path;

use lgwks_std::sign::PublicKey;

use super::journal_key::HostKey;
use super::receipt::{Verdict, key_id_of, parse_public_key, verify};
use super::{ExecError, Ledger, Shelves, gate, state_dir};

/// The state directory's store, opened (and created or migrated) under its lock: the
/// one home of the receipt key and the tenant key digests (larry#89).
pub(crate) fn state_ledger(read: &impl Fn(&str) -> Option<String>) -> Result<Ledger, ExecError> {
    Ledger::open(&state_dir(read)?)
}

/// The store already in `read`'s state directory and the row text of the tenant it
/// selects, leased from `shelves` so a request reuses the connection an earlier one
/// opened instead of reopening and re-parsing the schema (larry#910, larry#415). A store
/// that is not there is refused; the ask makes nothing (larry#836).
pub(crate) fn tenant_store(
    shelves: &Shelves,
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(Ledger, String), ExecError> {
    existing_store(Some(shelves), &state_dir(read)?, read)
}

/// The public half of the selected tenant's active receipt key, read-only: a
/// tenant with no key yet is refused, and no key is ever made here.
/// `larry key` and `larry verify` on an empty state directory refuse without
/// creating the store or minting a secret (larry#211).
pub fn state_public_key(read: impl Fn(&str) -> Option<String>) -> Result<PublicKey, ExecError> {
    let directory = state_dir(&read)?;
    let (ledger, tenant) = existing_store(None, &directory, &read)?;
    let host = reading_key(&ledger, &directory, &tenant, &read)?;
    ledger
        .active_receipt_key(&host, &tenant)?
        .map(|(_, public)| public)
        .ok_or(ExecError::NoReceiptKey)
}

/// The store already under `directory` and the selected tenant; no store is made.
fn existing_store(
    shelves: Option<&Shelves>,
    directory: &Path,
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(Ledger, String), ExecError> {
    if !directory.join("executor.db").exists() {
        return Err(ExecError::NoStore);
    }
    let (ledger, _, tenant) = Ledger::open_selected_on(shelves, directory, read)?;
    Ok((ledger, tenant))
}

/// The host key a read of `tenant`'s receipt keys needs. A tenant with no key
/// reads no key file. A read makes no host key, except while the store still
/// holds seeds from before they were derived: retiring them needs one.
fn reading_key(
    ledger: &Ledger,
    directory: &Path,
    tenant: &str,
    read: &impl Fn(&str) -> Option<String>,
) -> Result<HostKey, ExecError> {
    if !ledger.holds_receipt_key(tenant)? {
        return Err(ExecError::NoReceiptKey);
    }
    let state = std::fs::canonicalize(directory).map_err(ExecError::StateDir)?;
    let key = if ledger.holds_clear_seed()? {
        HostKey::from_env(read, &state)
    } else {
        HostKey::existing(read, &state)
    };
    Ok(key?)
}

/// The public key of `tenant` that the receipt in `bytes` names by its id, so a
/// receipt sealed before a rotation is checked under the key that sealed it.
pub(super) fn named_key(
    ledger: &Ledger,
    host: &HostKey,
    tenant: &str,
    bytes: &[u8],
) -> Result<PublicKey, ExecError> {
    let key_id = named_id(bytes)?;
    ledger
        .receipt_public_key(host, tenant, key_id)?
        .ok_or(ExecError::NoReceiptKey)
}

/// The key id the report in `bytes` names.
fn named_id(bytes: &[u8]) -> Result<i64, ExecError> {
    key_id_of(bytes).map_err(ExecError::Receipt)
}

/// Provisions the tenant-owned executor ledger before a local or remote door runs.
/// The policy text uses the same comma-separated scope names as `LARRY_POLICY`;
/// roots are canonicalized and bounded by the ledger owner. The tenant is the
/// selected one: `LARRY_TENANT` when it names one, else the store's default.
pub fn provision_tenant(
    read: impl Fn(&str) -> Option<String>,
    policy_text: &str,
    roots: &[&std::path::Path],
) -> Result<(), ExecError> {
    let state = state_dir(&read)?;
    let (ledger, _, tenant) = Ledger::open_selected(&state, &read)?;
    let policy = gate::policy_names(Some(policy_text))?;
    ledger.set_tenant_policy(&tenant, &policy)?;
    for root in roots {
        ledger.set_tenant_repo_root(&tenant, root)?;
    }
    Ok(())
}

/// The key a verifier trusts: `LARRY_RECEIPT_KEY` (64 hex characters) when it is
/// set, which needs no state directory, else the state directory's own key.
pub fn trusted_key(read: impl Fn(&str) -> Option<String>) -> Result<PublicKey, ExecError> {
    match read("LARRY_RECEIPT_KEY").filter(|value| !value.is_empty()) {
        Some(text) => parse_public_key(&text).map_err(ExecError::Receipt),
        None => state_public_key(read),
    }
}

/// Verifies a sealed report against the selected tenant's keys in the state
/// directory: the receipt's key id selects the key, so a rotated tenant
/// verifies old receipts by id and new ones under the new id, while another
/// tenant's receipt is refused as untrusted (larry#211).
///
/// # Errors
///
/// [`ExecError::NoStore`] when the store is absent, [`ExecError::NoReceiptKey`]
/// when the named key id is gone, and [`ExecError::Receipt`] when the report
/// is not a report this tenant sealed.
pub fn verify_state_report(
    read: impl Fn(&str) -> Option<String>,
    bytes: &[u8],
) -> Result<Verdict, ExecError> {
    let directory = state_dir(&read)?;
    let (ledger, tenant) = existing_store(None, &directory, &read)?;
    // A report that names no key id is refused before any key is read.
    named_id(bytes)?;
    let host = reading_key(&ledger, &directory, &tenant, &read)?;
    let trusted = named_key(&ledger, &host, &tenant, bytes)?;
    verify(bytes, &trusted).map_err(ExecError::Receipt)
}

/// Rotates the selected tenant's receipt key: appends the next key id and
/// returns it with the new public key. Old ids stay verifiable up to the kept
/// history; sealing moves to the new id at once (larry#211).
pub fn rotate_receipt_key(
    read: impl Fn(&str) -> Option<String>,
) -> Result<(i64, PublicKey), ExecError> {
    let directory = state_dir(&read)?;
    let (ledger, _, tenant) = Ledger::open_selected(&directory, &read)?;
    let state = std::fs::canonicalize(&directory).map_err(ExecError::StateDir)?;
    let host = HostKey::from_env(&read, &state)?;
    let (id, secret) = ledger.rotate_receipt_key(&host, &tenant)?;
    Ok((id, secret.public_key()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::sim_tree::scratch;
    use super::{HostKey, Ledger};

    /// The first seal mints key id 1 and read-only lookups never mint: an empty
    /// state directory has no key to read, the run path's mint is id 1, and a
    /// second mint moves the active id to 2 while id 1 still reads (larry#211).
    #[test]
    fn keys_first_seal_mints_key_id_one_and_reads_never_mint()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = scratch("keys-first-seal")?;
        let ledger = Ledger::open(&state)?;
        let host = HostKey::new([0x31; 32]);
        assert!(
            ledger.active_receipt_key(&host, "tenant")?.is_none(),
            "a read-only lookup mints nothing"
        );
        let (first, _) = ledger.signing_key_for(&host, "tenant")?;
        assert_eq!(first, 1, "the run path mints key id 1 first");
        assert!(
            ledger.active_receipt_key(&host, "tenant")?.is_some(),
            "the minted key reads back"
        );
        let (second, _) = ledger.rotate_receipt_key(&host, "tenant")?;
        assert_eq!(second, 2, "rotation moves the active id to 2");
        assert!(
            ledger.receipt_public_key(&host, "tenant", 1)?.is_some(),
            "id 1 still reads after rotation"
        );
        Ok(())
    }
}

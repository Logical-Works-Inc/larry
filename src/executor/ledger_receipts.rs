//! Each tenant's receipt signing keys, none of whose seeds is stored (larry#501,
//! ADR 0198).
//!
//! A key's ed25519 seed is the host key's keyed BLAKE3 over the tenant, the key id
//! and a random salt, so whoever holds `executor.db` alone cannot sign. A row keeps
//! the salt, the public key and a tag under the host key, so a row this host did not
//! write, or one that was changed or moved, is refused typed. A rotation appends the
//! next key id, and every earlier id keeps verifying.
//!
//! A store written before this change held seeds in clear. The first call that has
//! the host key retires each of them to a row that only verifies, makes the next
//! key id, then rewrites the file so no seed byte stays in it. A seed that was read
//! before that call is not made secret again, which is why it never signs again.

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension, TransactionBehavior};
use lgwks_std::sign::{PublicKey, SecretKey};

use super::Ledger;
use crate::executor::ExecError;
use crate::executor::journal_key::HostKey;

/// Step 16 (15 to 16, larry#501): the signer rows, the mark of an unfinished rewrite,
/// and the doors an older build would store a clear seed through, closed.
pub(super) const SIGNERS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS receipt_signers(\
    tenant TEXT NOT NULL, key_id INTEGER NOT NULL CHECK (key_id >= 1), \
    salt BLOB CHECK (length(salt) = 32), public BLOB NOT NULL CHECK (length(public) = 32), \
    tag BLOB NOT NULL CHECK (length(tag) = 32), PRIMARY KEY(tenant, key_id)); \
    CREATE TABLE IF NOT EXISTS receipt_scrub(id INTEGER PRIMARY KEY CHECK (id = 1)); \
    CREATE TRIGGER IF NOT EXISTS receipt_key_closed BEFORE INSERT ON receipt_key \
    BEGIN SELECT RAISE(ABORT, 'a receipt seed is never stored (larry#501)'); END; \
    CREATE TRIGGER IF NOT EXISTS receipt_keys_closed BEFORE INSERT ON receipt_keys \
    BEGIN SELECT RAISE(ABORT, 'a receipt seed is never stored (larry#501)'); END;";

/// Opens the message a seed is derived from.
const SEED_DOMAIN: &[u8] = b"larry.receipt.seed.v1\0";
/// Opens the message a row is tagged by.
const ROW_DOMAIN: &[u8] = b"larry.receipt.row.v1\0";

/// Key ids a tenant keeps for verification, newest first.
const MAX_KEY_HISTORY: i64 = 16;

/// One row this host's key wrote.
struct Signer {
    /// The id a receipt names.
    key_id: i64,
    /// What the seed is derived with; `None` for a retired key, which only verifies.
    salt: Option<[u8; 32]>,
    /// The public half.
    public: PublicKey,
}

/// A row's columns as stored, before its tag is checked.
type Columns = (i64, Option<Vec<u8>>, Vec<u8>, Vec<u8>);

/// `domain`, the tenant, the key id and `rest`: no tenant text holds a NUL, and the
/// id is eight bytes, so no two rows share a message.
fn message(domain: &[u8], tenant: &str, key_id: i64, rest: &[&[u8]]) -> Vec<u8> {
    let mut message = [domain, tenant.as_bytes(), &[0], &key_id.to_be_bytes()].concat();
    for part in rest {
        message.extend_from_slice(part);
    }
    message
}

/// The signing key `salt` names for this tenant and id on this host.
fn derived(host: &HostKey, tenant: &str, key_id: i64, salt: &[u8; 32]) -> SecretKey {
    SecretKey::from_seed(
        *host
            .derive(&message(SEED_DOMAIN, tenant, key_id, &[salt]))
            .as_bytes(),
    )
}

/// The tag of a row: the public key is 32 bytes and the salt 32, or absent.
fn tag(
    host: &HostKey,
    tenant: &str,
    key_id: i64,
    salt: Option<&[u8]>,
    public: &[u8],
) -> lgwks_std::hash::Digest {
    let salted: &[u8] = match salt {
        Some(salt) => salt,
        None => &[],
    };
    host.derive(&message(ROW_DOMAIN, tenant, key_id, &[public, salted]))
}

/// The row `columns` hold for `tenant`, when this host's key wrote it.
fn checked(host: &HostKey, tenant: &str, columns: Columns) -> Result<Signer, ExecError> {
    let (key_id, salt, public, stored) = columns;
    let refused = || ExecError::ForeignReceiptKey { key_id };
    let expected = tag(host, tenant, key_id, salt.as_deref(), &public);
    let Ok(stored) = <[u8; 32]>::try_from(stored) else {
        return Err(refused());
    };
    if !expected.ct_eq(&lgwks_std::hash::Digest::from_bytes(stored)) {
        return Err(refused());
    }
    let salt = match salt.map(<[u8; 32]>::try_from) {
        None => None,
        Some(Ok(salt)) => Some(salt),
        Some(Err(_)) => return Err(refused()),
    };
    let Ok(public) = <[u8; 32]>::try_from(public) else {
        return Err(refused());
    };
    let Ok(public) = PublicKey::from_bytes(public) else {
        return Err(refused());
    };
    Ok(Signer {
        key_id,
        salt,
        public,
    })
}

impl Ledger {
    /// Whether this tenant holds a receipt key, retired, active or not yet retired.
    pub(crate) fn holds_receipt_key(&self, tenant: &str) -> Result<bool, ExecError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM receipt_signers WHERE tenant = ?1) \
                 OR EXISTS(SELECT 1 FROM receipt_keys WHERE tenant = ?1)",
                rusqlite::params![tenant],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ExecError::Sql)
    }

    /// Whether a seed from before the change is still a row of this store.
    pub(crate) fn holds_clear_seed(&self) -> Result<bool, ExecError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM receipt_keys) OR EXISTS(SELECT 1 FROM receipt_key)",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ExecError::Sql)
    }

    /// The receipt signing key this tenant seals under, derived from the active
    /// (newest) row, or from a new key id 1 on first use. Only a run path calls
    /// this; reads use [`Ledger::active_receipt_key`], which never mints.
    pub(crate) fn signing_key_for(
        &self,
        host: &HostKey,
        tenant: &str,
    ) -> Result<(i64, SecretKey), ExecError> {
        self.retire_clear_seeds(host)?;
        if self.signer(host, tenant, None)?.is_none() {
            self.mint(host, tenant, 1)?;
        }
        self.active_signer(host, tenant)
    }

    /// Appends this tenant's next key id and returns it with its secret, so new
    /// seals move while old receipts still verify by id. History past
    /// [`MAX_KEY_HISTORY`] is dropped, oldest first. No earlier row is read, so a
    /// store whose rows another host wrote can be moved on to this one's key.
    pub(crate) fn rotate_receipt_key(
        &self,
        host: &HostKey,
        tenant: &str,
    ) -> Result<(i64, SecretKey), ExecError> {
        self.retire_clear_seeds(host)?;
        self.mint(host, tenant, self.next_key_id(tenant)?)?;
        self.active_signer(host, tenant)
    }

    /// The active receipt key id and public key, if this tenant holds one; a
    /// tenant with no key yet reads as none, and no key is made (larry#211).
    pub(crate) fn active_receipt_key(
        &self,
        host: &HostKey,
        tenant: &str,
    ) -> Result<Option<(i64, PublicKey)>, ExecError> {
        self.retire_clear_seeds(host)?;
        Ok(self
            .signer(host, tenant, None)?
            .map(|signer| (signer.key_id, signer.public)))
    }

    /// The public key this tenant's key id `key_id` names, retired or active, for
    /// verifying a receipt that names it.
    pub(crate) fn receipt_public_key(
        &self,
        host: &HostKey,
        tenant: &str,
        key_id: i64,
    ) -> Result<Option<PublicKey>, ExecError> {
        self.retire_clear_seeds(host)?;
        Ok(self
            .signer(host, tenant, Some(key_id))?
            .map(|signer| signer.public))
    }

    /// The newest row of this tenant as a signing key. A newest row with no salt is
    /// a retired key standing where the active one was, which no write of this
    /// build leaves, so it is refused like any other changed row.
    fn active_signer(&self, host: &HostKey, tenant: &str) -> Result<(i64, SecretKey), ExecError> {
        let signer = self
            .signer(host, tenant, None)?
            .ok_or(ExecError::KeyMissing)?;
        let key_id = signer.key_id;
        let salt = signer.salt.ok_or(ExecError::ForeignReceiptKey { key_id })?;
        Ok((key_id, derived(host, tenant, key_id, &salt)))
    }

    /// This tenant's row `wanted`, or its newest, checked against the host key.
    fn signer(
        &self,
        host: &HostKey,
        tenant: &str,
        wanted: Option<i64>,
    ) -> Result<Option<Signer>, ExecError> {
        self.conn
            .query_row(
                "SELECT key_id, salt, public, tag FROM receipt_signers \
                 WHERE tenant = ?1 AND (?2 IS NULL OR key_id = ?2) ORDER BY key_id DESC LIMIT 1",
                rusqlite::params![tenant, wanted],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(ExecError::Sql)?
            .map(|columns| checked(host, tenant, columns))
            .transpose()
    }

    /// One more than this tenant's newest key id.
    fn next_key_id(&self, tenant: &str) -> Result<i64, ExecError> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(key_id), 0) + 1 FROM receipt_signers WHERE tenant = ?1",
                rusqlite::params![tenant],
                |row| row.get::<_, i64>(0),
            )
            .map_err(ExecError::Sql)
    }

    /// Makes this tenant's key id `key_id` from a new salt. A caller that lost the
    /// race for that id writes nothing and reads the winner's row.
    fn mint(&self, host: &HostKey, tenant: &str, key_id: i64) -> Result<(), ExecError> {
        let salt = lgwks_std::random::bytes::<32>().map_err(ExecError::Entropy)?;
        let public = derived(host, tenant, key_id, &salt).public_key();
        self.keep_signer(host, tenant, key_id, Some(&salt), public)?;
        self.conn
            .execute(
                "DELETE FROM receipt_signers WHERE tenant = ?1 AND key_id NOT IN \
                 (SELECT key_id FROM receipt_signers WHERE tenant = ?1 \
                 ORDER BY key_id DESC LIMIT ?2)",
                rusqlite::params![tenant, MAX_KEY_HISTORY],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Writes one tagged row, unless that id already holds one.
    fn keep_signer(
        &self,
        host: &HostKey,
        tenant: &str,
        key_id: i64,
        salt: Option<&[u8; 32]>,
        public: PublicKey,
    ) -> Result<(), ExecError> {
        let public = public.to_bytes();
        let salted = salt.map(<[u8; 32]>::as_slice);
        let tag = tag(host, tenant, key_id, salted, &public);
        self.conn
            .execute(
                "INSERT OR IGNORE INTO receipt_signers (tenant, key_id, salt, public, tag) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    tenant,
                    key_id,
                    salted,
                    public.as_slice(),
                    tag.as_bytes().as_slice()
                ],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Retires every seed stored before the change and rewrites the file without
    /// it. One transaction moves them, so a start that dies inside it leaves every
    /// row where it was; the rewrite's mark is part of that transaction, so a start
    /// that dies after it is finished by the next one.
    fn retire_clear_seeds(&self, host: &HostKey) -> Result<(), ExecError> {
        if self.holds_clear_seed()? {
            self.move_clear_seeds(host)?;
        }
        self.finish_scrub()
    }

    /// The transaction of [`Ledger::retire_clear_seeds`].
    fn move_clear_seeds(&self, host: &HostKey) -> Result<(), ExecError> {
        let transaction =
            rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
                .map_err(ExecError::Sql)?;
        // One row at a time, oldest id first within a tenant, so memory holds one
        // seed whatever the store holds.
        while let Some((tenant, key_id, stored)) = self.first_clear_seed()? {
            let seed = <[u8; 32]>::try_from(stored.as_slice()).map_err(ExecError::KeySeedLength)?;
            let public = SecretKey::from_seed(seed).public_key();
            self.keep_signer(host, &tenant, key_id, None, public)?;
            self.conn
                .execute(
                    "DELETE FROM receipt_keys WHERE tenant = ?1 AND key_id = ?2",
                    rusqlite::params![tenant, key_id],
                )
                .map_err(ExecError::Sql)?;
            if !self.holds_clear_seed_of(&tenant)? {
                self.mint(host, &tenant, self.next_key_id(&tenant)?)?;
            }
        }
        self.conn
            .execute_batch(
                "DELETE FROM receipt_key; INSERT OR IGNORE INTO receipt_scrub (id) VALUES (1);",
            )
            .map_err(ExecError::Sql)?;
        transaction.commit().map_err(ExecError::Sql)
    }

    /// The next seed still stored in clear.
    fn first_clear_seed(&self) -> Result<Option<(String, i64, Vec<u8>)>, ExecError> {
        self.conn
            .query_row(
                "SELECT tenant, key_id, seed FROM receipt_keys ORDER BY tenant, key_id LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(ExecError::Sql)
    }

    /// Whether this tenant still has a seed stored in clear.
    fn holds_clear_seed_of(&self, tenant: &str) -> Result<bool, ExecError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM receipt_keys WHERE tenant = ?1)",
                rusqlite::params![tenant],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ExecError::Sql)
    }

    /// Rewrites the database and empties its write-ahead log, so a deleted seed is
    /// in neither. A checkpoint another reader holds back keeps the mark, and the
    /// next call tries again.
    fn finish_scrub(&self) -> Result<(), ExecError> {
        let due = self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM receipt_scrub)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(ExecError::Sql)?;
        if !due {
            return Ok(());
        }
        self.conn.execute_batch("VACUUM").map_err(ExecError::Sql)?;
        let held_back = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(ExecError::Sql)?;
        if !held_back {
            self.conn
                .execute("DELETE FROM receipt_scrub", [])
                .map_err(ExecError::Sql)?;
        }
        Ok(())
    }
}

/// Seeded simulations of the seed at rest: the upgrade, a start that dies inside
/// it, and rows that were changed or moved.
#[cfg(test)]
#[path = "sim_receipt_seed.rs"]
mod sim;

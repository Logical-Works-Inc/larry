//! The evidence a recovery keeps of a run whose executor died (larry#502, ADR 0257):
//! one row per dead run's id in `run_evidence`, its journal's bytes kept whole, held to
//! the tenant's row, byte and day quota the way a kept report is (larry#781).
//!
//! A keyed retry whose key derives that id reads the row and never runs the body again;
//! a restore reads it by key too, so neither lists the journals directory. Past a quota
//! the oldest evidence leaves first, so the newest runs stay answerable: the window is
//! the newest `evidence_rows` rows and `evidence_mib` bytes of the tenant, each at most
//! `evidence_days` old. A run older than that window may run again.

use std::collections::BTreeSet;
use std::time::Duration;

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension, Transaction, TransactionBehavior};

use super::Ledger;
use crate::executor::ExecError;
use crate::executor::rlimit::{CommandLimits, Which};

/// Schema step 24 (larry#502, ADR 0257): the recovered and refused evidence of each dead
/// run, its tenant and its age, the per-tenant tally the writing transaction moves, and the
/// three quota entries of the limits row. A row from before carries no tenant: it counts
/// against nobody, answers the retry whose id derives it, and expires after the shipped
/// window. `evidence_usage` is the reports' tally shape, so a sweep reads one row however
/// many dead runs a tenant holds.
pub(super) const EVIDENCE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_evidence(\
    task_id TEXT PRIMARY KEY, tenant TEXT NOT NULL DEFAULT '', \
    kind INTEGER NOT NULL CHECK (kind IN (0, 1)), journal BLOB NOT NULL, \
    bytes INTEGER NOT NULL DEFAULT 0, kept_at INTEGER NOT NULL DEFAULT 0); \
    CREATE INDEX IF NOT EXISTS run_evidence_tenant ON run_evidence(tenant, kept_at); \
    CREATE TABLE evidence_usage(tenant TEXT PRIMARY KEY, held_rows INTEGER NOT NULL, \
        held_bytes INTEGER NOT NULL); \
    CREATE TRIGGER evidence_added AFTER INSERT ON run_evidence WHEN NEW.tenant != '' BEGIN \
        INSERT INTO evidence_usage VALUES (NEW.tenant, 1, NEW.bytes) ON CONFLICT (tenant) \
        DO UPDATE SET held_rows = held_rows + 1, held_bytes = held_bytes + excluded.held_bytes; \
    END; \
    CREATE TRIGGER evidence_removed AFTER DELETE ON run_evidence BEGIN \
        UPDATE evidence_usage SET held_rows = held_rows - 1, held_bytes = held_bytes - OLD.bytes \
        WHERE tenant = OLD.tenant; \
    END; \
    ALTER TABLE tenant_command_limits ADD COLUMN evidence_rows INTEGER NOT NULL DEFAULT 100000; \
    ALTER TABLE tenant_command_limits ADD COLUMN evidence_mib INTEGER NOT NULL DEFAULT 4096; \
    ALTER TABLE tenant_command_limits ADD COLUMN evidence_days INTEGER NOT NULL DEFAULT 30;";

/// Bytes in one MiB, the unit of `evidence_mib`.
const BYTES_PER_MIB: u64 = 1_048_576;

/// Milliseconds in one day, the unit of `evidence_days`.
const MILLIS_PER_DAY: u64 = 86_400_000;

/// The rows one eviction pass reads at once: the oldest first, deleted until the tally fits.
const EVICTED_AT_ONCE: i64 = 256;

/// What a recovery made of one dead run's journal, as its retry reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Evidence {
    /// The journal replayed and its reservation settled as unknown.
    Recovered,
    /// The journal's bytes were refused, so the run's outcome is unknown.
    Refused,
}

impl Evidence {
    /// The denial line a retry is answered with: the earlier run's outcome is exactly what
    /// nobody observed, so nothing here reaches the world again (larry#394).
    pub(crate) const fn line(self) -> &'static str {
        match self {
            Self::Recovered => "gate: the run was recovered from its journal as unknown",
            Self::Refused => {
                "gate: the run's journal was refused and set aside; its outcome is unknown"
            }
        }
    }

    /// The value the store keeps for it.
    const fn code(self) -> i64 {
        match self {
            Self::Recovered => 0,
            Self::Refused => 1,
        }
    }

    /// The evidence `code` names, `None` for a value the store never writes.
    const fn named(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Recovered),
            1 => Some(Self::Refused),
            _ => None,
        }
    }
}

/// One dead run's evidence as one sweep writes it.
pub(crate) struct KeptRun<'row> {
    /// The run's id, as its journal was named.
    pub(crate) task_id: &'row str,
    /// The tenant the journal named, `''` when it named none.
    pub(crate) tenant: &'row str,
    /// What the recovery made of the journal.
    pub(crate) evidence: Evidence,
    /// The journal's bytes, kept whole so the evidence can be replayed.
    pub(crate) journal: &'row [u8],
}

/// The start of the window of `days` that ends at `now`, in milliseconds since the epoch.
fn cutoff(now: i64, days: u64) -> Result<i64, ExecError> {
    let window = i64::try_from(days.saturating_mul(MILLIS_PER_DAY))?;
    Ok(now.saturating_sub(window))
}

impl Ledger {
    /// The evidence a state directory kept of `task_id`, read by key: `tenant`'s own row, or
    /// a row that named no tenant, which answers whichever retry derives the id. Another
    /// tenant's row is nobody else's (CWE-639).
    ///
    /// # Errors
    ///
    /// [`ExecError::Sql`] when the statement fails, and the typed statement error for a
    /// stored kind the schema never writes.
    pub(crate) fn evidence(
        &self,
        tenant: &str,
        task_id: &str,
    ) -> Result<Option<Evidence>, ExecError> {
        let row = self
            .conn
            .query_row(
                "SELECT kind FROM run_evidence WHERE task_id = ?1 AND tenant IN (?2, '')",
                rusqlite::params![task_id, tenant],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        match row {
            Some(code) => Evidence::named(code)
                .map(Some)
                .ok_or_else(|| ExecError::Sql(rusqlite::Error::IntegralValueOutOfRange(0, code))),
            None => Ok(None),
        }
    }

    /// Records one sweep's dead runs at `now`, in one immediate transaction: each tenant's
    /// evidence past its day window expires, each run's row is inserted unless its id already
    /// holds one, and each tenant's oldest rows leave until its tally is inside its row and
    /// byte quota. Returns how many rows the store now holds for their tenants.
    ///
    /// # Errors
    ///
    /// The store's errors, including a limits row that does not read back.
    pub(crate) fn keep_evidence(
        &self,
        rows: &[KeptRun<'_>],
        now: Duration,
    ) -> Result<(), ExecError> {
        if rows.is_empty() {
            return Ok(());
        }
        let now = i64::try_from(now.as_millis())?;
        let writing = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        // A row that named no tenant is nobody's: it keeps the shipped window, as a report
        // from before the tenant column does (larry#781).
        let shipped = CommandLimits::SHIPPED;
        writing
            .execute(
                "DELETE FROM run_evidence WHERE tenant = '' AND kept_at < ?1",
                rusqlite::params![cutoff(now, shipped.get(Which::EvidenceDays))?],
            )
            .map_err(ExecError::Sql)?;
        let tenants: BTreeSet<&str> = rows.iter().map(|row| row.tenant).collect();
        for tenant in tenants {
            let limits = if tenant.is_empty() {
                shipped
            } else {
                self.command_limits(tenant)?
            };
            writing
                .execute(
                    "DELETE FROM run_evidence WHERE tenant = ?1 AND kept_at < ?2",
                    rusqlite::params![tenant, cutoff(now, limits.get(Which::EvidenceDays))?],
                )
                .map_err(ExecError::Sql)?;
            for row in rows.iter().filter(|row| row.tenant == tenant) {
                let bytes = i64::try_from(row.journal.len())?;
                writing
                    .execute(
                        "INSERT INTO run_evidence (task_id, tenant, kind, journal, bytes, kept_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (task_id) DO NOTHING",
                        rusqlite::params![
                            row.task_id,
                            tenant,
                            row.evidence.code(),
                            row.journal,
                            bytes,
                            now
                        ],
                    )
                    .map_err(ExecError::Sql)?;
            }
            evict_oldest(&writing, tenant, limits)?;
        }
        writing.commit().map_err(ExecError::Sql)
    }
}

/// Deletes `tenant`'s oldest rows until its rows and bytes fit its quota, one pass of
/// [`EVICTED_AT_ONCE`] at a time. A row's age is its `kept_at`, then the order it was
/// recorded in, so two rows of one sweep leave in the order they were written. A sweep whose
/// own rows exceed the quota keeps the newest of them: the retry that follows it reads a row
/// the store kept, never one it dropped and then could not answer. The newest row stays even
/// when it alone passes the byte quota, a bounded single journal over it, so a retry is never
/// left with nothing the store kept.
fn evict_oldest(
    writing: &Transaction<'_>,
    tenant: &str,
    limits: CommandLimits,
) -> Result<(), ExecError> {
    let usage = writing
        .query_row(
            "SELECT held_rows, held_bytes FROM evidence_usage WHERE tenant = ?1",
            rusqlite::params![tenant],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(ExecError::Sql)?;
    // A tenant that keeps no evidence has no tally row.
    let (mut held_rows, mut held_bytes) = match usage {
        Some((rows, bytes)) => (rows, bytes),
        None => (0, 0),
    };
    let max_rows = i64::try_from(limits.get(Which::EvidenceRows))?;
    let max_bytes = i64::try_from(limits.get(Which::EvidenceMib).saturating_mul(BYTES_PER_MIB))?;
    let mut oldest = writing
        .prepare(
            "SELECT task_id, bytes FROM run_evidence WHERE tenant = ?1 \
             ORDER BY kept_at ASC, rowid ASC LIMIT ?2",
        )
        .map_err(ExecError::Sql)?;
    while held_rows > max_rows || held_bytes > max_bytes {
        let rows = oldest
            .query_map(rusqlite::params![tenant, EVICTED_AT_ONCE], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(ExecError::Sql)?
            .collect::<Result<Vec<(String, i64)>, rusqlite::Error>>()
            .map_err(ExecError::Sql)?;
        if rows.is_empty() {
            return Ok(());
        }
        for (task_id, bytes) in rows {
            if held_rows <= max_rows && held_bytes <= max_bytes {
                return Ok(());
            }
            // The rows delete oldest-first, so one row left is the newest: it stays,
            // past the byte quota when it alone passes it, rather than leaving the
            // retry that follows with nothing the store kept.
            if held_rows <= 1 {
                return Ok(());
            }
            writing
                .execute(
                    "DELETE FROM run_evidence WHERE task_id = ?1 AND tenant = ?2",
                    rusqlite::params![task_id, tenant],
                )
                .map_err(ExecError::Sql)?;
            held_rows = held_rows.saturating_sub(1);
            held_bytes = held_bytes.saturating_sub(bytes);
        }
    }
    Ok(())
}

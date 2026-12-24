//! A tenant's kept reports (larry#182, larry#781, ADR 0208): the sealed report of each
//! keyed run, read and written by its tenant only, and held to that tenant's row, byte
//! and day quota.
//!
//! A keyed run claims its row before it runs. The claim is one immediate transaction: it
//! removes the records past their retention window, answers a record already kept, or
//! inserts a hold while the tenant is under both quotas. A hold (`held`) is a run that
//! has not sealed yet, or was killed before it did: it holds no bytes and counts as a
//! row. The byte quota is read at the claim, so the reports of runs claimed before it
//! filled are still kept whole: a record is never dropped after its run.

use std::time::Duration;

use lgwks_deps::storefront::rusqlite::{self, OptionalExtension, Transaction, TransactionBehavior};

use super::Ledger;
use crate::executor::rlimit::{CommandLimits, Which};
use crate::executor::{ExecError, ReceiptError, Report};

/// Schema of the sealed-report table, version 4 (larry#182 defect 3): one row per
/// keyed run id, holding the report exactly as it was printed. A client retry
/// whose key derives that id is answered from this row, so the body never runs a
/// second time. The row is the run's own evidence, so it is never overwritten by
/// a later run of the same id.
pub(super) const REPORT_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS reports(task_id TEXT PRIMARY KEY, \
    task_digest TEXT NOT NULL, report BLOB NOT NULL);";

/// Schema step 18 (larry#781): the tenant of each report and live group, what a report
/// counts against a quota and since when, and the three quota entries of the limits row.
/// A row from before has no tenant: it counts against nobody, answers the retry whose id
/// derives it, and expires after the shipped window from this step. `report_usage` holds
/// each tenant's rows and bytes, moved by triggers in the writing transaction, so a claim
/// reads one row however many reports the tenant keeps.
pub(super) const OWNED_SCHEMA: &str = "ALTER TABLE reports ADD COLUMN tenant TEXT NOT NULL DEFAULT ''; \
    ALTER TABLE reports ADD COLUMN bytes INTEGER NOT NULL DEFAULT 0; \
    ALTER TABLE reports ADD COLUMN kept_at INTEGER NOT NULL DEFAULT 0; \
    ALTER TABLE reports ADD COLUMN held INTEGER NOT NULL DEFAULT 0; \
    UPDATE reports SET bytes = length(report), \
        kept_at = CAST(strftime('%s', 'now') AS INTEGER) * 1000; \
    CREATE INDEX IF NOT EXISTS reports_tenant ON reports(tenant, kept_at); \
    CREATE TABLE report_usage(tenant TEXT PRIMARY KEY, held_rows INTEGER NOT NULL, \
        held_bytes INTEGER NOT NULL); \
    CREATE TRIGGER report_added AFTER INSERT ON reports WHEN NEW.tenant != '' BEGIN \
        INSERT INTO report_usage VALUES (NEW.tenant, 1, NEW.bytes) ON CONFLICT (tenant) \
        DO UPDATE SET held_rows = held_rows + 1, held_bytes = held_bytes + excluded.held_bytes; \
    END; \
    CREATE TRIGGER report_filled AFTER UPDATE OF bytes ON reports BEGIN \
        UPDATE report_usage SET held_bytes = held_bytes + NEW.bytes - OLD.bytes \
        WHERE tenant = NEW.tenant; \
    END; \
    CREATE TRIGGER report_removed AFTER DELETE ON reports BEGIN \
        UPDATE report_usage SET held_rows = held_rows - 1, held_bytes = held_bytes - OLD.bytes \
        WHERE tenant = OLD.tenant; \
    END; \
    ALTER TABLE live_groups ADD COLUMN tenant TEXT NOT NULL DEFAULT ''; \
    ALTER TABLE tenant_command_limits ADD COLUMN report_rows INTEGER NOT NULL DEFAULT 100000; \
    ALTER TABLE tenant_command_limits ADD COLUMN report_mib INTEGER NOT NULL DEFAULT 4096; \
    ALTER TABLE tenant_command_limits ADD COLUMN report_days INTEGER NOT NULL DEFAULT 30;";

/// Bytes in one MiB, the unit of `report_mib`.
const BYTES_PER_MIB: u64 = 1_048_576;

/// Milliseconds in one day, the unit of `report_days`.
const MILLIS_PER_DAY: u64 = 86_400_000;

/// What a keyed run's claim on its report row found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// The run of this id already sealed: these are its report's bytes.
    Kept(Vec<u8>),
    /// No report is kept yet and the run may go on.
    Open {
        /// Whether this claim made the hold, so a run that seals nothing gives it back.
        made: bool,
    },
}

/// One kept report as a list names it (larry#836).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    /// The run's id.
    pub(crate) task_id: String,
    /// The digest of the task the run was of.
    pub(crate) task_digest: String,
    /// The sealed report's length.
    pub(crate) bytes: i64,
    /// When the report was kept, in milliseconds since the epoch.
    pub(crate) kept_at_ms: i64,
}

/// The start of the window of `days` that ends at `now`, in milliseconds since the epoch.
fn cutoff(now: i64, days: u64) -> Result<i64, ExecError> {
    let window = i64::try_from(days.saturating_mul(MILLIS_PER_DAY))?;
    Ok(now.saturating_sub(window))
}

/// `now` as the store keeps it: milliseconds since the epoch.
fn millis(now: Duration) -> Result<i64, ExecError> {
    Ok(i64::try_from(now.as_millis())?)
}

impl Ledger {
    /// The sealed report `tenant`'s run `task_id` recorded, if the store holds one no
    /// longer than `limit` bytes. A keyed run id a retry derives reads its earlier run's
    /// report here, so the body is never dispatched twice (larry#182).
    ///
    /// # Errors
    ///
    /// [`ExecError::Sql`] when the statement fails, and [`ExecError::Receipt`] when
    /// the recorded bytes are longer than `limit`, refused rather than truncated.
    pub(crate) fn report(
        &self,
        tenant: &str,
        task_id: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, ExecError> {
        let row = self
            .conn
            .query_row(
                "SELECT report FROM reports \
                 WHERE task_id = ?1 AND tenant IN (?2, '') AND held = 0",
                rusqlite::params![task_id, tenant],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        match row {
            Some(recorded) if recorded.len() > limit => {
                Err(ExecError::Receipt(ReceiptError::TooLarge {
                    len: recorded.len(),
                }))
            }
            other => Ok(other),
        }
    }

    /// `tenant`'s kept reports from the newest, at most `limit` of them, and with `after`
    /// (when it was kept, task id) only those before that place. The rows are the record
    /// itself, so no second table can drift from them. A hold has no report yet and a row
    /// from before tenants is nobody's, so neither is listed (larry#836, CWE-639).
    pub(crate) fn kept_reports(
        &self,
        tenant: &str,
        after: Option<(i64, &str)>,
        limit: usize,
    ) -> Result<Vec<Kept>, ExecError> {
        let limit = i64::try_from(limit)?;
        match after {
            None => self.kept_rows(
                "SELECT task_id, task_digest, bytes, kept_at FROM reports \
                 WHERE tenant = ?1 AND held = 0 \
                 ORDER BY kept_at DESC, task_id DESC LIMIT ?2",
                rusqlite::params![tenant, limit],
            ),
            // The row-value comparison ranges the (tenant, kept_at) index, so a later page
            // costs no more than the first.
            Some((at, id)) => self.kept_rows(
                "SELECT task_id, task_digest, bytes, kept_at FROM reports \
                 WHERE tenant = ?1 AND held = 0 AND (kept_at, task_id) < (?3, ?4) \
                 ORDER BY kept_at DESC, task_id DESC LIMIT ?2",
                rusqlite::params![tenant, limit, at, id],
            ),
        }
    }

    /// The rows `query` selects, as a list names them.
    fn kept_rows(
        &self,
        query: &str,
        bound: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Kept>, ExecError> {
        let mut statement = self.conn.prepare(query).map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map(bound, |row| {
                Ok(Kept {
                    task_id: row.get(0)?,
                    task_digest: row.get(1)?,
                    bytes: row.get(2)?,
                    kept_at_ms: row.get(3)?,
                })
            })
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<Vec<Kept>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// The task digest and sealed bytes of `tenant`'s own kept report of `task_id`, and
    /// `None` for any id the tenant keeps no report of: another tenant's, an unknown one, a
    /// hold's and one from before tenants (larry#836, CWE-639).
    pub(crate) fn kept_report(
        &self,
        tenant: &str,
        task_id: &str,
    ) -> Result<Option<(String, Vec<u8>)>, ExecError> {
        self.conn
            .query_row(
                "SELECT task_digest, report FROM reports \
                 WHERE task_id = ?1 AND tenant = ?2 AND held = 0",
                rusqlite::params![task_id, tenant],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(ExecError::Sql)
    }

    /// Claims the row `tenant`'s keyed run `task_id` keeps its report in, at `now` since
    /// the epoch and under the quota entries of `limits`.
    ///
    /// # Errors
    ///
    /// [`ExecError::ReportQuota`] when the tenant is at its row or byte quota and holds no
    /// row of this id, the store's errors and [`Ledger::report`]'s.
    pub(crate) fn claim_report(
        &self,
        tenant: &str,
        task_id: &str,
        task_digest: &str,
        limits: CommandLimits,
        now: Duration,
        limit: usize,
    ) -> Result<Claim, ExecError> {
        let now = millis(now)?;
        let claim = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)?;
        for (owner, days) in [
            (tenant, limits.get(Which::ReportDays)),
            ("", CommandLimits::SHIPPED.get(Which::ReportDays)),
        ] {
            claim
                .execute(
                    "DELETE FROM reports WHERE tenant = ?1 AND kept_at < ?2",
                    rusqlite::params![owner, cutoff(now, days)?],
                )
                .map_err(ExecError::Sql)?;
        }
        let found = if let Some(kept) = self.report(tenant, task_id, limit)? {
            Ok(Claim::Kept(kept))
        } else if self.holds_report(tenant, task_id)? {
            Ok(Claim::Open { made: false })
        } else if let Some(refusal) = self.past_quota(tenant, limits)? {
            Err(refusal)
        } else {
            // The insert adds this hold or fails: another tenant's row of the id is refused
            // by the primary key.
            claim
                .execute(
                    "INSERT INTO reports \
                     (task_id, tenant, task_digest, report, bytes, kept_at, held) \
                     VALUES (?1, ?2, ?3, X'', 0, ?4, 1)",
                    rusqlite::params![task_id, tenant, task_digest, now],
                )
                .map_err(ExecError::Sql)?;
            Ok(Claim::Open { made: true })
        };
        // Committed on a refusal too, so what the window expired stays expired.
        claim.commit().map_err(ExecError::Sql)?;
        found
    }

    /// Whether `tenant` already holds a row of `task_id`, kept or held, one from before the
    /// tenant column included.
    ///
    /// # Errors
    ///
    /// [`ExecError::Sql`] when the statement fails.
    pub(crate) fn holds_report(&self, tenant: &str, task_id: &str) -> Result<bool, ExecError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM reports WHERE task_id = ?1 AND tenant IN (?2, ''))",
                rusqlite::params![task_id, tenant],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ExecError::Sql)
    }

    /// The refusal of one more row for `tenant`, when its rows or bytes are at the quota.
    fn past_quota(
        &self,
        tenant: &str,
        limits: CommandLimits,
    ) -> Result<Option<ExecError>, ExecError> {
        let used = self
            .conn
            .query_row(
                "SELECT held_rows, held_bytes FROM report_usage WHERE tenant = ?1",
                rusqlite::params![tenant],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(ExecError::Sql)?;
        // A tenant that never kept a report has no usage row.
        let (rows, bytes) = match used {
            Some((rows, bytes)) => (u64::try_from(rows)?, u64::try_from(bytes)?),
            None => (0, 0),
        };
        let (max_rows, max_mib) = (limits.get(Which::ReportRows), limits.get(Which::ReportMib));
        let refusal = |which: Which, limit| ExecError::ReportQuota {
            name: which.name(),
            limit,
        };
        if rows >= max_rows {
            Ok(Some(refusal(Which::ReportRows, max_rows)))
        } else if bytes >= max_mib.saturating_mul(BYTES_PER_MIB) {
            Ok(Some(refusal(Which::ReportMib, max_mib)))
        } else {
            Ok(None)
        }
    }

    /// Ends the claim of the keyed run `of` (tenant, task id, task digest) that returned
    /// `ran`: a sealed report fills the row, and a run that sealed nothing gives back the
    /// hold this claim `made`.
    ///
    /// # Errors
    ///
    /// The run's own, with the release's as its cleanup, and the store's.
    pub(crate) fn settle_report(
        &self,
        of: (&str, &str, &str),
        made: bool,
        ran: Result<Report, ExecError>,
        now: Duration,
    ) -> Result<Report, ExecError> {
        let (tenant, task_id, task_digest) = of;
        let release = || {
            if made {
                self.release_report(tenant, task_id)
            } else {
                Ok(())
            }
        };
        match ran {
            Ok(report) if report.carries_a_seal() => {
                self.keep_report(tenant, task_id, task_digest, report.bytes(), now)?;
                Ok(report)
            }
            Ok(report) => {
                release()?;
                Ok(report)
            }
            Err(cause) => match release() {
                Ok(()) => Err(cause),
                Err(fault) => Err(ExecError::cleanup(
                    cause,
                    "the report row claim could not be released",
                    fault,
                )),
            },
        }
    }

    /// Records `report` as `tenant`'s evidence of `task_id`, filling its hold, unless that
    /// id already holds a report: the first run's record is the run, and a later one under
    /// the id would be a second claim about one request (larry#182 defect 3).
    pub(crate) fn keep_report(
        &self,
        tenant: &str,
        task_id: &str,
        task_digest: &str,
        report: &[u8],
        now: Duration,
    ) -> Result<(), ExecError> {
        self.conn
            .execute(
                "INSERT INTO reports (task_id, tenant, task_digest, report, bytes, kept_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT (task_id) DO UPDATE SET report = excluded.report, \
                 bytes = excluded.bytes, kept_at = excluded.kept_at, held = 0 \
                 WHERE reports.tenant = excluded.tenant AND reports.held = 1",
                rusqlite::params![
                    task_id,
                    tenant,
                    task_digest,
                    report,
                    i64::try_from(report.len())?,
                    millis(now)?
                ],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Gives back `tenant`'s hold of `task_id`: a run that sealed nothing keeps no row. A
    /// kept report is never removed here.
    pub(crate) fn release_report(&self, tenant: &str, task_id: &str) -> Result<(), ExecError> {
        self.conn
            .execute(
                "DELETE FROM reports WHERE task_id = ?1 AND tenant = ?2 AND held = 1",
                rusqlite::params![task_id, tenant],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }
}

/// Seeded simulations of the kept reports' tenants and quotas (larry#781).
#[cfg(all(test, unix))]
#[path = "sim_reports.rs"]
mod sim;

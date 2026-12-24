//! The ledger of process groups a run has started and not yet settled, the
//! receipt keys' public halves and the tenant's model routes, in
//! `<state>/executor.db` (larry#85, larry#86, larry#201, larry#501).

use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use lgwks_deps::storefront::rusqlite;
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::process::{ProcessIdentity, reap_orphaned_group};

use super::ExecError;
use super::run::await_gone;
use crate::faults::Faults;

/// Schema of the live-group table, version 1. `IF NOT EXISTS` because two executors
/// starting at once on one state directory both read `user_version` 0 and both run the
/// step: `lgwks_deps::sqlite::migrate` reads the version and applies the step outside one
/// transaction (logicalworks-crates#872).
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS live_groups(task_id TEXT NOT NULL, pid INTEGER NOT NULL, \
    started TEXT NOT NULL, PRIMARY KEY(pid, started));";

/// Schema of the receipt key table, version 2: at most one row, a 32-byte ed25519 seed.
const KEY_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS receipt_key(id INTEGER PRIMARY KEY CHECK (id = 1), \
    seed BLOB NOT NULL CHECK (length(seed) = 32));";

/// Schema of the tenant key table, version 3 (larry#89): one BLAKE3 digest per tenant,
/// as 64 hex characters; the key itself is shown once and never stored.
const TENANT_KEY_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS tenant_keys(tenant TEXT PRIMARY KEY, \
    digest TEXT NOT NULL CHECK (length(digest) = 64));";

/// Owner-only mode for the store and its write-ahead files: they hold every
/// tenant's reports and transcripts.
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o600;

/// The store's file names under the state directory, the database first.
const STORE_FILES: [&str; 3] = ["executor.db", "executor.db-wal", "executor.db-shm"];

/// Makes `state` and then each of `names` below it, one level at a time, each readable by
/// its owner alone, and returns the last one: the one way a directory of the state tree is
/// made, since it holds every tenant's work trees and journals (larry#782,
/// ADR 0212, CWE-732).
///
/// # Errors
///
/// The error of the level that could not be made, read or narrowed. A level another user
/// owns and left open is refused here, because its mode cannot be changed.
pub(crate) fn private_tree(state: &Path, names: &[&str]) -> io::Result<PathBuf> {
    let mut path = state.to_path_buf();
    owner_only(&path)?;
    for name in names {
        path.push(name);
        owner_only(&path)?;
    }
    Ok(path)
}

/// Makes `path` and any missing parent with the owner-only mode, then takes the group and
/// other bits off it when it already had them. An owner bit is never added.
#[cfg(unix)]
fn owner_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7700))
}

/// A system with no owner-only mode keeps no state tree: every level is refused.
#[cfg(not(unix))]
fn owner_only(_path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no owner-only directory mode here",
    ))
}

/// What the file system says of the store's file, made empty and owner-only when it is not
/// there. An existing file is never opened here: closing the descriptor would drop the locks
/// this process's connections hold on it.
#[cfg(unix)]
fn store_meta(database: &Path) -> io::Result<Metadata> {
    use std::os::unix::fs::OpenOptionsExt as _;

    match std::fs::metadata(database) {
        Err(missing) if missing.kind() == io::ErrorKind::NotFound => std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(OWNER_ONLY)
            .open(database)?
            .metadata(),
        read => read,
    }
}

/// A system with no owner-only mode keeps no store.
#[cfg(not(unix))]
fn store_meta(_database: &Path) -> io::Result<Metadata> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Takes `path` down to the owner-only mode when it is wider or narrower; a file that is not
/// there is left so. An unchanged mode writes nothing, since a write moves the change time a
/// lease is judged by.
#[cfg(unix)]
fn narrowed(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let done = match std::fs::metadata(path) {
        Ok(meta) if meta.permissions().mode() & 0o7777 == OWNER_ONLY => Ok(()),
        Ok(_) => std::fs::set_permissions(path, std::fs::Permissions::from_mode(OWNER_ONLY)),
        Err(cause) => Err(cause),
    };
    match done {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// A system with no owner-only mode narrows no store file.
#[cfg(not(unix))]
fn narrowed(_path: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// `conn`, once its file, now at `stamp`, is the one its log was written over. It is asked
/// again only when the file changed: by a checkpoint, or by a copy (larry#1052).
fn judged(mut conn: pool::Lease, stamp: epochs::Stamp) -> Result<pool::Lease, ExecError> {
    if conn.judged.is_none_or(|(seen, _)| seen != stamp) {
        let now = conn.judge()?;
        conn.judged = Some((stamp, now));
    }
    Ok(conn)
}

/// The sqlite table of live process groups, keyed by pid and start time.
#[non_exhaustive]
pub(crate) struct Ledger {
    /// The open connection to `executor.db`, leased from its store's shelf and handed back
    /// when the ledger drops (larry#910).
    conn: pool::Lease,
}

impl Ledger {
    /// Opens, creating if needed, the ledger under the state directory.
    ///
    /// Executors starting together on one state directory open the store at once:
    /// `lgwks_deps::sqlite::open` sets its 60 s busy timeout before its first
    /// statement and moves a fresh file to WAL under a blocking kernel lock
    /// (logicalworks-crates#873), and `migrate` runs each step in one immediate
    /// transaction (#872). Every wait is the store's busy handler, which sleeps, so
    /// a waiter leaves the core to the holder (larry#398 removed the lock loop that
    /// spun beside it).
    ///
    /// The store holds tenant records, so it is created owner-only before SQLite
    /// opens it (SQLite gives the write-ahead files the database's mode), and a
    /// store left wider by an earlier release is narrowed on every open, as is
    /// the state directory itself (larry#782).
    ///
    /// # Errors
    ///
    /// [`ExecError::StateDir`] when the state directory cannot be made, and the
    /// store, key-store and migration errors of each step.
    pub(crate) fn open(state_dir: &Path) -> Result<Ledger, ExecError> {
        Self::open_on(None, state_dir)
    }

    /// [`Ledger::open`] served from `shelves`: a connection already opened on this very
    /// file skips the open and its schema parse, and `migrate` still reads the version on
    /// every lease (larry#910).
    ///
    /// # Errors
    ///
    /// The errors of [`Ledger::open`]. A connection that refuses to roll back what a dropped
    /// ledger left open is never served: it is reported on standard error and another is.
    pub(crate) fn open_shelved(shelves: &Shelves, state_dir: &Path) -> Result<Ledger, ExecError> {
        Self::open_on(
            Some((shelves, &Faults::operator(Some(state_dir)))),
            state_dir,
        )
    }

    /// [`Ledger::open`], from `shelves` when there are any. A refused rollback is reported on
    /// the channel beside them, which the state directory's host claimed (larry#1053).
    ///
    /// # Errors
    ///
    /// The errors of [`Ledger::open`].
    pub(crate) fn open_on(
        shelves: Option<(&Shelves, &Faults)>,
        state_dir: &Path,
    ) -> Result<Ledger, ExecError> {
        let conn = Self::connect(shelves, state_dir)?;
        // The steps are positional: the migrator runs the statements past the
        // file's version in order, so a shipped step never moves. Main's price
        // step claimed 8 first (larry#204) and its route-prompts step 9
        // (larry#205, #534); the tenant key step appends as 10
        // (larry#211 part B) and the residency step as 11 (larry#203). The TUI
        // session table appends as 12 (larry#256), the model budgets as 13
        // (larry#672), the patch undo records as 14 (larry#640), the command
        // limits as 15 (larry#499), the receipt signer rows as 16 (larry#501)
        // and the added MCP servers as 17 (larry#685). The tenant columns of
        // reports and live groups and the report quota entries append as 18
        // (larry#781), the proof floors as 19 (larry#711), the running tasks as
        // 20 (larry#772), the skills turned off as 21 (larry#795), the
        // session checkpoints as 22 (larry#886), the recovery attempts as
        // 23 (larry#866), the run evidence as 24 (larry#502) and the key
        // epochs as 25 (larry#1052).
        lgwks_deps::sqlite::migrate(
            &conn,
            epochs::EPOCH_VERSION,
            &[
                SCHEMA,
                KEY_SCHEMA,
                TENANT_KEY_SCHEMA,
                reports::REPORT_SCHEMA,
                routes::ROUTE_SCHEMA,
                policy::POLICY_SCHEMA,
                policy::REPO_ROOT_SCHEMA,
                routes::PRICE_SCHEMA,
                routes::ROUTE_PROMPT_SCHEMA,
                tenant::STEP_TEN,
                routes::RESIDENCY_SCHEMA,
                sessions::SESSIONS_SCHEMA,
                budgets::BUDGET_SCHEMA,
                patches::PATCH_SCHEMA,
                limits::LIMITS_SCHEMA,
                receipts::SIGNERS_SCHEMA,
                mcp::MCP_SCHEMA,
                reports::OWNED_SCHEMA,
                floor::FLOOR_SCHEMA,
                runs::RUNNING_SCHEMA,
                skills_off::SKILLS_SCHEMA,
                checkpoints::CHECKPOINT_SCHEMA,
                recovery::ATTEMPTS_SCHEMA,
                evidence::EVIDENCE_SCHEMA,
                epochs::EPOCH_SCHEMA,
            ],
        )
        .map_err(ExecError::Ledger)?;
        for name in STORE_FILES {
            narrowed(&state_dir.join(name)).map_err(ExecError::KeyStore)?;
        }
        let ledger = Ledger { conn };
        let tenant = ledger.dir_tenant(state_dir)?;
        ledger.backfill_tenant(&lgwks_std::hex::encode(tenant.as_bytes()))?;
        Ok(ledger)
    }

    /// A connection to `state_dir`'s store whose file is the one its log was written over
    /// (larry#1052). The store's lock is taken first, so a restore under way is waited for.
    fn connect(
        shelves: Option<(&Shelves, &Faults)>,
        state_dir: &Path,
    ) -> Result<pool::Lease, ExecError> {
        let database = state_dir.join("executor.db");
        let hold = restore::hold_store(state_dir)?;
        loop {
            let meta = store_meta(&database).map_err(ExecError::KeyStore)?;
            let file = pool::FileId::of(&meta)?;
            let stamp = epochs::Stamp::of(&meta).map_err(ExecError::KeyStore)?;
            let fresh = || epochs::open(&database);
            let leased = match shelves {
                Some((shelves, faults)) => {
                    shelves.lease(&database, file, faults, fresh, |connection| {
                        connection.execute_batch("ROLLBACK")
                    })
                }
                None => fresh().map(pool::alone),
            };
            let judged = leased
                .and_then(|conn| judged(conn, stamp))
                .and_then(|mut conn| conn.trim().map(|()| conn));
            if matches!(judged, Err(ExecError::StoreOverwritten { .. })) {
                let now = store_meta(&database).map_err(ExecError::KeyStore)?;
                if pool::FileId::of(&now)? != file {
                    // A file renamed over the store since `meta` was read is a new store.
                    continue;
                }
            }
            let mut conn = judged?;
            if conn.hold.is_none() {
                conn.hold = Some(hold);
            }
            return Ok(conn);
        }
    }

    /// Stores `digest` as `tenant`'s one key digest, replacing an earlier one, so
    /// issuing again rotates the key. A tenant with no key yet is stored only while
    /// the store holds fewer than `cap` keys, checked in the same statement, so two
    /// issuers racing at the cap never both land (larry#397). `false` when nothing
    /// was written because the store is full.
    pub(crate) fn set_tenant_key(
        &self,
        tenant: &str,
        digest: &str,
        cap: u32,
    ) -> Result<bool, ExecError> {
        self.change_keys(&format!("{tenant}:{digest}"), |writing| {
            writing.execute(
                "INSERT INTO tenant_keys (tenant, digest) SELECT ?1, ?2 \
                 WHERE EXISTS (SELECT 1 FROM tenant_keys WHERE tenant = ?1) \
                 OR (SELECT COUNT(*) FROM tenant_keys) < ?3 \
                 ON CONFLICT (tenant) DO UPDATE SET digest = excluded.digest",
                rusqlite::params![tenant, digest, i64::from(cap)],
            )
        })
    }

    /// Every (tenant, digest hex) pair, at most `limit` of them.
    pub(crate) fn tenant_keys(&self, limit: u32) -> Result<Vec<(String, String)>, ExecError> {
        let bound = i64::from(limit);
        let mut statement = self
            .conn
            .prepare("SELECT tenant, digest FROM tenant_keys ORDER BY tenant LIMIT ?1")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map([bound], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<Vec<(String, String)>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// How many tenant keys the store holds.
    pub(crate) fn tenant_key_count(&self) -> Result<i64, ExecError> {
        self.conn
            .query_row("SELECT COUNT(*) FROM tenant_keys", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(ExecError::Sql)
    }

    /// Deletes `tenant`'s key digest, so its key is refused from the next reload;
    /// `false` when the tenant held no key.
    pub(crate) fn remove_tenant_key(&self, tenant: &str) -> Result<bool, ExecError> {
        self.change_keys(tenant, |writing| {
            writing.execute(
                "DELETE FROM tenant_keys WHERE tenant = ?1",
                rusqlite::params![tenant],
            )
        })
    }

    /// Records a group that a task of `tenant` has started.
    #[cfg(unix)]
    pub(crate) fn insert(
        &self,
        tenant: &str,
        task_id: &str,
        identity: &ProcessIdentity,
    ) -> Result<(), ExecError> {
        self.conn
            .execute(
                "INSERT INTO live_groups (tenant, task_id, pid, started) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![tenant, task_id, identity.pid(), identity.started()],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }

    /// Removes a group that has settled.
    #[cfg(unix)]
    pub(crate) fn remove(&self, identity: &ProcessIdentity) -> Result<(), ExecError> {
        self.forget(i64::from(identity.pid()), identity.started())
    }

    /// Settles every recorded group: a damaged row is dropped, a live group is reaped and
    /// its row dropped. Returns how many rows were dropped.
    ///
    /// The group waits read one deadline from `clock`, the caller's, so one clock covers
    /// this reap and no wait is decided by a count of yields (larry#268). The run path
    /// builds it with [`crate::runtime::live_clock`], the way the gate builds its own; a
    /// simulation passes a virtual clock so the deadline passes with no real time
    /// (larry#308).
    ///
    /// A row whose task `held` says is still running belongs to a concurrent executor on this
    /// state directory, and is left alone: reaping it killed that run's command (larry#456).
    pub(crate) fn reap(
        &self,
        clock: &Clock,
        held: impl Fn(&str) -> Result<bool, ExecError>,
    ) -> Result<usize, ExecError> {
        self.reap_with(&held, |pgid| {
            await_gone(clock, || {
                lgwks_std::process::process_group_exists(pgid).map_err(ExecError::Reap)
            })
        })
    }

    /// The row loop over a group-gone answer: `true` when the group is gone, `false` when it
    /// outlived the caller's deadline. A row is dropped only once its group is gone, so a
    /// surviving group keeps its row and the next start tries again (INVARIANTS, larry#214).
    /// The probe is the caller's, so the simulation drives the same loop on a clock it moves.
    fn reap_with<E>(
        &self,
        held: &dyn Fn(&str) -> Result<bool, ExecError>,
        mut group_gone: impl FnMut(i32) -> Result<bool, E>,
    ) -> Result<usize, E>
    where
        E: From<ExecError>,
    {
        let rows = self.rows()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut settled = 0_usize;
        for (task_id, pid, started) in rows {
            if held(&task_id)? {
                continue;
            }
            // A row no identity can be rebuilt from was damaged or written by something
            // else: reaping against it would be a guess, so it is dropped unsignalled.
            let identity = match i32::try_from(pid) {
                Ok(narrow_pid) => match ProcessIdentity::new(narrow_pid, &started) {
                    Ok(identity) => identity,
                    Err(_damaged) => {
                        self.forget(pid, &started)?;
                        settled = settled.saturating_add(1);
                        continue;
                    }
                },
                Err(_out_of_range) => {
                    self.forget(pid, &started)?;
                    settled = settled.saturating_add(1);
                    continue;
                }
            };
            reap_orphaned_group(&identity).map_err(ExecError::Reap)?;
            if !group_gone(identity.pid())? {
                continue;
            }
            self.forget(pid, &started)?;
            settled = settled.saturating_add(1);
        }
        Ok(settled)
    }

    /// The task ids that still hold a recorded group.
    pub(crate) fn live_tasks(&self) -> Result<Vec<String>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT DISTINCT task_id FROM live_groups ORDER BY task_id")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<Vec<String>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// Every recorded (task, pid, start time) row.
    fn rows(&self) -> Result<Vec<(String, i64, String)>, ExecError> {
        let mut statement = self
            .conn
            .prepare("SELECT task_id, pid, started FROM live_groups")
            .map_err(ExecError::Sql)?;
        let mapped = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(ExecError::Sql)?;
        mapped
            .collect::<Result<Vec<(String, i64, String)>, rusqlite::Error>>()
            .map_err(ExecError::Sql)
    }

    /// Deletes the row for one (pid, start time) pair.
    fn forget(&self, pid: i64, started: &str) -> Result<(), ExecError> {
        self.conn
            .execute(
                "DELETE FROM live_groups WHERE pid = ?1 AND started = ?2",
                rusqlite::params![pid, started],
            )
            .map_err(ExecError::Sql)?;
        Ok(())
    }
}

/// The tenant's command limits row (larry#499), a child module so the connection stays private.
#[path = "ledger_limits.rs"]
pub(super) mod limits;

/// A tenant's kept reports and their quota (larry#781), a child module so the connection
/// stays private.
#[path = "ledger_reports.rs"]
pub(super) mod reports;

/// The model budgets every door of the state directory spends from (larry#672).
#[path = "ledger_budgets.rs"]
mod budgets;

/// The TUI session rows, kept apart from the process rows.
#[path = "ledger_sessions.rs"]
pub(crate) mod sessions;

/// The undo records of the patches sessions are writing (larry#640).
#[path = "ledger_patches.rs"]
mod patches;

/// The MCP servers a tenant added (larry#685).
#[path = "ledger_mcp.rs"]
pub(super) mod mcp;

/// The skills a tenant turned off (larry#795).
#[path = "ledger_skills.rs"]
mod skills_off;

/// The route table's reads and writes (larry#201), a child module so the
/// connection stays private to the ledger.
#[path = "ledger_routes.rs"]
mod routes;

/// The tenant policy and repository-root records, kept apart from process rows.
#[path = "ledger_policy.rs"]
mod policy;

/// The per-tenant proof floors a delegated run is sealed against (larry#711).
#[path = "ledger_floor.rs"]
mod floor;

/// The running tasks a person may withdraw from outside them (larry#772).
#[path = "ledger_runs.rs"]
pub(super) mod runs;

/// Each session's checkpoint before every step (larry#886).
#[path = "ledger_checkpoints.rs"]
pub(super) mod checkpoints;

/// The failed recovery attempts of each kept journal (larry#866).
#[path = "ledger_recovery.rs"]
mod recovery;

/// The evidence a recovery keeps of each dead run (larry#502).
pub(super) mod evidence;

/// The epochs of the tenant keys, which name the file a log belongs to (larry#1052).
pub(crate) mod epochs;

/// `larry restore`, and the lock every open store holds against it (larry#1052).
pub(super) mod restore;

/// The stored default tenant and the tenant selection (larry#211 part B), a child
/// module so the connection stays private.
#[path = "ledger_tenant.rs"]
mod tenant;

/// Each tenant's receipt signing keys, derived and never stored (larry#501).
#[path = "ledger_receipts.rs"]
mod receipts;

/// The store's opened, migrated connections, reused per store (larry#910).
#[path = "ledger_pool.rs"]
mod pool;
pub(crate) use pool::Shelves;

/// Seeded adversarial simulations of the report rows a keyed retry answers from
/// (larry#182 defect 3).
#[cfg(all(test, unix))]
#[path = "sim_ledger.rs"]
mod sim;

/// Ledger tests: a dead leader and a damaged row are both settled.
#[cfg(all(test, unix))]
mod tests {
    use crate::contracts::authority::Scope;
    use lgwks_deps::storefront::rusqlite;
    use lgwks_std::process::ProcessIdentity;

    use super::Ledger;

    /// A pid no live process holds: the largest positive `i32` less one.
    const DEAD_PID: i32 = 2_147_483_646;

    /// A fresh state directory: empty when it is made and removed when its guard drops, so a
    /// process id the system reuses never lands a test in a stale tree (larry#267).
    fn scratch_directory() -> Result<crate::executor::sim_tree::Scratch, crate::sim_error::SimError>
    {
        crate::executor::sim_tree::scratch("larry-ledger")
    }

    /// The start-time string this platform's process identity reads: the kinfo form on macOS
    /// (the proc form is Linux-only and is refused elsewhere as unsupported).
    const PLATFORM_START: &str = if cfg!(target_os = "linux") {
        "proc:x:1"
    } else {
        "kinfo:1.000000"
    };

    /// A dead leader's row and a damaged row are settled by reap, leaving the ledger empty.
    #[test]
    fn sim_ledger_reaps_a_dead_leader_and_a_damaged_row() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = scratch_directory()?;
        let ledger = Ledger::open(&directory)?;
        let dead = ProcessIdentity::new(DEAD_PID, PLATFORM_START)?;
        ledger.insert("tenant", "task-a", &dead)?;
        assert_eq!(
            ledger.live_tasks()?,
            vec!["task-a".to_owned()],
            "one live task is listed after insert"
        );
        ledger.remove(&dead)?;
        assert!(
            ledger.live_tasks()?.is_empty(),
            "removal empties the ledger"
        );
        ledger.insert("tenant", "task-b", &dead)?;
        ledger.conn.execute(
            "INSERT INTO live_groups (task_id, pid, started) VALUES (?1, ?2, ?3)",
            rusqlite::params!["task-c", DEAD_PID, "zzz"],
        )?;
        let clock = crate::runtime::live_clock()?;
        assert_eq!(
            ledger.reap(&clock, |_task| Ok(false))?,
            2,
            "the dead-leader row and the damaged row are both settled"
        );
        assert!(ledger.live_tasks()?.is_empty(), "reap leaves no row behind");
        Ok(())
    }

    /// A row whose task a live run still holds is another executor's command on this state
    /// directory: the start-up reap neither signals its group nor drops its row (larry#456).
    #[test]
    fn a_held_task_group_is_never_reaped() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::process::CommandExt;
        let directory = scratch_directory()?;
        let ledger = Ledger::open(&directory)?;
        let mut running = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()?;
        let pid = i32::try_from(running.id())?;
        let identity = lgwks_std::process::identify_process(pid)?.ok_or("the group vanished")?;
        ledger.insert("tenant", "task-held", &identity)?;
        let clock = crate::runtime::live_clock()?;
        let settled = ledger.reap(&clock, |task| Ok(task == "task-held"));
        let group_up = lgwks_std::process::process_group_exists(pid);
        let killed = running.kill();
        let reaped = running.wait();
        assert_eq!(settled?, 0, "a held task's row is not settled");
        assert!(
            group_up?,
            "a held task's group is still running after the reap"
        );
        assert_eq!(
            ledger.live_tasks()?,
            vec!["task-held".to_owned()],
            "its row stays"
        );
        killed?;
        reaped?;
        Ok(())
    }

    /// A group that survives its reap keeps its row, so the next start tries again. The
    /// row's identity names a start the live group does not carry, so the reap reads it
    /// as reused and signals nothing; the group stays up and its row stays with it (larry#214).
    #[test]
    fn a_surviving_group_keeps_its_row() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::process::CommandExt;
        let directory = scratch_directory()?;
        let ledger = Ledger::open(&directory)?;
        let mut survivor = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()?;
        let pid = i32::try_from(survivor.id())?;
        let stranger = ProcessIdentity::new(pid, PLATFORM_START)?;
        ledger.insert("tenant", "task-s", &stranger)?;
        let clock = crate::runtime::live_clock()?;
        let settled = ledger.reap(&clock, |_task| Ok(false));
        let group_up = lgwks_std::process::process_group_exists(pid);
        // The survivor is stopped before any assert, so a failing one leaves no process behind;
        // a stop that fails is the test's failure too.
        let killed = survivor.kill();
        let reaped = survivor.wait();
        assert_eq!(settled?, 0, "a surviving group settles no row");
        assert!(group_up?, "the group is still running after the reap");
        killed?;
        reaped?;
        Ok(())
    }

    /// At the cap a new tenant's key writes nothing and says so, while a keyed tenant still
    /// rotates; under the cap a new tenant is stored (larry#397).
    #[test]
    fn a_tenant_key_past_the_cap_writes_nothing_and_a_rotation_still_lands()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = scratch_directory()?;
        let ledger = Ledger::open(&directory)?;
        let digest = |nibble: char| nibble.to_string().repeat(64);
        assert!(
            ledger.set_tenant_key("ada", &digest('a'), 2)?,
            "under the cap"
        );
        assert!(
            ledger.set_tenant_key("bo", &digest('b'), 2)?,
            "the last slot"
        );
        assert!(
            !ledger.set_tenant_key("cy", &digest('c'), 2)?,
            "past the cap"
        );
        assert!(
            ledger.set_tenant_key("ada", &digest('d'), 2)?,
            "a rotation at the cap"
        );
        assert_eq!(
            ledger.tenant_keys(8)?,
            [
                (String::from("ada"), digest('d')),
                (String::from("bo"), digest('b'))
            ],
            "the refused tenant wrote no row and the rotation replaced the digest"
        );
        Ok(())
    }

    /// Policy and repository roots are durable tenant records. Authorization is
    /// component-bounded, rejects the state directory, and refuses another root.
    #[test]
    fn sim_tenant_policy_and_repository_roots_survive_reopen()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = scratch_directory()?;
        let root = scratch_directory()?;
        let repository = root.join("repo");
        std::fs::create_dir_all(&repository)?;
        let policy = [Scope::FileRead, Scope::ProcessSpawn]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        let ledger = Ledger::open(&state)?;
        ledger.set_tenant_policy("tenant", &policy)?;
        ledger.set_tenant_repo_root("tenant", &root)?;
        assert_eq!(ledger.tenant_policy("tenant")?, policy);
        assert!(
            ledger
                .authorized_repo("tenant", &state, &repository, false)
                .is_ok()
        );
        assert!(matches!(
            ledger.authorized_repo("tenant", &state, &state.join("ws"), false),
            Err(crate::executor::ExecError::RepoPath { .. })
        ));
        drop(ledger);
        let reopened = Ledger::open(&state)?;
        assert_eq!(reopened.tenant_policy("tenant")?, policy);
        assert!(
            reopened
                .authorized_repo("tenant", &state, &root, false)
                .is_ok()
        );
        Ok(())
    }

    /// A recorded report is read back at exactly its byte bound and refused one
    /// byte past it, an id with no report is none, and a later record never
    /// replaces the first under one id (larry#182 defect 3).
    #[test]
    fn a_report_at_its_byte_bound_is_read_and_one_byte_past_is_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = scratch_directory()?;
        let ledger = Ledger::open(&directory)?;
        let report = [7_u8; 16];
        let now = std::time::Duration::from_secs(1);
        ledger.keep_report("tenant", "run-a", "digest-a", &report, now)?;
        assert_eq!(
            ledger.report("tenant", "run-a", report.len())?,
            Some(report.to_vec()),
            "a report exactly at the bound is read whole"
        );
        assert!(
            matches!(
                ledger.report("tenant", "run-a", report.len().saturating_sub(1)),
                Err(crate::executor::ExecError::Receipt(_))
            ),
            "a report one byte past the bound is refused, never truncated"
        );
        assert_eq!(
            ledger.report("tenant", "run-b", report.len())?,
            None,
            "an id with no record reads as none"
        );
        ledger.keep_report("tenant", "run-a", "digest-b", &[9_u8; 8], now)?;
        assert_eq!(
            ledger.report("tenant", "run-a", report.len())?,
            Some(report.to_vec()),
            "the first record under one id is the run"
        );
        Ok(())
    }

    /// Openers racing on one fresh state directory: every first open waits for the
    /// one switching the store to WAL instead of failing "database is locked"
    /// (larry#131, logicalworks-crates#873). Each round is a new directory, so
    /// every round races the creation itself.
    #[test]
    fn concurrent_first_opens_of_one_fresh_ledger_all_succeed()
    -> Result<(), Box<dyn std::error::Error>> {
        /// Openers per round: past the two executors the journey starts.
        const OPENERS: usize = 16;
        /// Rounds, each on a fresh directory.
        const ROUNDS: usize = 8;
        for _round in 0..ROUNDS {
            let directory = scratch_directory()?;
            let barrier = std::sync::Barrier::new(OPENERS);
            let refusals = std::thread::scope(|scope| {
                let openers: Vec<_> = (0..OPENERS)
                    .map(|_opener| {
                        scope.spawn(|| {
                            barrier.wait();
                            Ledger::open(&directory)
                                .map(drop)
                                .map_err(|error| error.to_string())
                        })
                    })
                    .collect();
                openers
                    .into_iter()
                    .filter_map(|opener| match opener.join() {
                        Ok(Ok(())) => None,
                        Ok(Err(refusal)) => Some(refusal),
                        Err(_panicked) => Some("an opener panicked".to_owned()),
                    })
                    .collect::<Vec<String>>()
            });
            assert_eq!(
                refusals,
                Vec::<String>::new(),
                "every concurrent first open succeeds"
            );
        }
        Ok(())
    }
}

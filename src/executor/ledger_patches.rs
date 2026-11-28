//! The undo records of the patches sessions are writing (larry#640): one
//! `patch_writes` row per patch and one `patch_files` row per file it changes
//! and per folder it makes, written in one transaction before the first byte and
//! deleted once the last write has landed. The ledger owns the SQL and the row
//! shape; [`crate::executor::patch_undo`] owns what a record means.

use std::path::{Path, PathBuf};

use lgwks_deps::storefront::rusqlite::{
    self, Connection, OptionalExtension as _, Transaction, TransactionBehavior,
};

use super::ExecError;

/// Schema of the patch undo records, migration step 13 (larry#640).
pub(super) const PATCH_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS patch_writes(id TEXT PRIMARY KEY, \
    task_id TEXT NOT NULL, root BLOB NOT NULL); \
    CREATE TABLE IF NOT EXISTS patch_files(patch TEXT NOT NULL, folder INTEGER NOT NULL, \
    seq INTEGER NOT NULL, path TEXT NOT NULL, before TEXT, mode INTEGER, after TEXT, \
    PRIMARY KEY(patch, folder, seq), CHECK((before IS NULL) = (mode IS NULL)));";

/// Most records one start looks at, newest first; the rest wait for the next
/// start, so a backlog never stalls a run without bound.
const MAX_LISTED: i64 = 1024;

/// A file as it was before a patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Before {
    /// Its whole text.
    pub(crate) text: String,
    /// Its permission bits.
    pub(crate) mode: u32,
}

/// One file a patch changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchedFile {
    /// The repo-relative path.
    pub(crate) path: String,
    /// The file before the patch; none when the patch creates it.
    pub(crate) before: Option<Before>,
    /// The BLAKE3 hex of what the patch leaves; none when it removes the file.
    pub(crate) after: Option<String>,
}

/// Everything needed to give a folder back as it was before one patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchRecord {
    /// The record's id, a UUID version 7: it also names the patch's temporary
    /// files.
    pub(crate) id: String,
    /// The folder the patch writes in.
    pub(crate) root: PathBuf,
    /// The files it changes, in write order.
    pub(crate) files: Vec<PatchedFile>,
    /// The folders it makes, a parent before its children.
    pub(crate) folders: Vec<String>,
}

/// The folder as the bytes the store keeps, exactly as the system names it.
#[cfg(unix)]
fn stored_root(root: &Path) -> rusqlite::Result<&[u8]> {
    use std::os::unix::ffi::OsStrExt as _;

    // A relative folder would resolve wherever a later start runs.
    if !root.is_absolute() {
        return Err(rusqlite::Error::InvalidPath(root.to_path_buf()));
    }
    Ok(root.as_os_str().as_bytes())
}

/// A folder name has no byte form to keep here, so no patch is recorded.
#[cfg(not(unix))]
fn stored_root(root: &Path) -> rusqlite::Result<&[u8]> {
    Err(rusqlite::Error::InvalidPath(root.to_path_buf()))
}

/// The folder the stored `bytes` name.
#[cfg(unix)]
fn named_root(bytes: Vec<u8>) -> rusqlite::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let root = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    if !root.is_absolute() {
        return Err(rusqlite::Error::InvalidPath(root));
    }
    Ok(root)
}

/// Stored bytes name no folder here.
#[cfg(not(unix))]
fn named_root(_bytes: Vec<u8>) -> rusqlite::Result<PathBuf> {
    Err(rusqlite::Error::InvalidPath(PathBuf::new()))
}

/// The file rows of `record`, in write order, then its folder rows.
fn insert(step: &Connection, task_id: &str, record: &PatchRecord) -> rusqlite::Result<()> {
    step.execute(
        "INSERT INTO patch_writes (id, task_id, root) VALUES (?1, ?2, ?3)",
        rusqlite::params![record.id, task_id, stored_root(&record.root)?],
    )?;
    let mut row = step.prepare(
        "INSERT INTO patch_files (patch, folder, seq, path, before, mode, after) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for (seq, file) in (0_i64..).zip(&record.files) {
        let before = file.before.as_ref();
        row.execute(rusqlite::params![
            record.id,
            false,
            seq,
            file.path,
            before.map(|held| held.text.as_str()),
            before.map(|held| held.mode),
            file.after
        ])?;
    }
    for (seq, folder) in (0_i64..).zip(&record.folders) {
        row.execute(rusqlite::params![
            record.id,
            true,
            seq,
            folder,
            None::<&str>,
            None::<u32>,
            None::<&str>
        ])?;
    }
    Ok(())
}

/// The record `id`, `None` when it was cleared.
fn read(step: &Connection, id: &str) -> rusqlite::Result<Option<PatchRecord>> {
    let root: Option<Vec<u8>> = step
        .query_row(
            "SELECT root FROM patch_writes WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(root) = root else {
        return Ok(None);
    };
    let mut record = PatchRecord {
        id: id.to_owned(),
        root: named_root(root)?,
        files: Vec::new(),
        folders: Vec::new(),
    };
    let mut rows = step.prepare(
        "SELECT folder, path, before, mode, after FROM patch_files \
         WHERE patch = ?1 ORDER BY folder, seq",
    )?;
    let mut found = rows.query(rusqlite::params![id])?;
    while let Some(row) = found.next()? {
        let path: String = row.get(1)?;
        if row.get::<_, bool>(0)? {
            record.folders.push(path);
            continue;
        }
        let text: Option<String> = row.get(2)?;
        let mode: Option<u32> = row.get(3)?;
        record.files.push(PatchedFile {
            path,
            before: text.zip(mode).map(|(text, mode)| Before { text, mode }),
            after: row.get(4)?,
        });
    }
    Ok(Some(record))
}

/// Deletes the record `id` and its rows.
fn delete(step: &Connection, id: &str) -> rusqlite::Result<()> {
    step.execute("DELETE FROM patch_files WHERE patch = ?1", [id])?;
    step.execute("DELETE FROM patch_writes WHERE id = ?1", [id])?;
    Ok(())
}

impl super::Ledger {
    /// One transaction that holds the store's write lock from its start, so two
    /// processes never work one record at once.
    fn patch_step(&self) -> Result<Transaction<'_>, ExecError> {
        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(ExecError::Sql)
    }

    /// Records `record` for the run `task_id`, whole or not at all.
    pub(crate) fn patch_begin(&self, task_id: &str, record: &PatchRecord) -> Result<(), ExecError> {
        let step = self.patch_step()?;
        insert(&step, task_id, record).map_err(ExecError::Sql)?;
        step.commit().map_err(ExecError::Sql)
    }

    /// Forgets the record `id`: its patch has landed or is undone.
    pub(crate) fn patch_clear(&self, id: &str) -> Result<(), ExecError> {
        let step = self.patch_step()?;
        delete(&step, id).map_err(ExecError::Sql)?;
        step.commit().map_err(ExecError::Sql)
    }

    /// The (record id, run id) of the records still held, newest first: a later
    /// patch of one file is undone before the one it was written over.
    pub(crate) fn patch_records(&self) -> Result<Vec<(String, String)>, ExecError> {
        let mut rows = self
            .conn
            .prepare("SELECT id, task_id FROM patch_writes ORDER BY id DESC LIMIT ?1")
            .map_err(ExecError::Sql)?;
        rows.query_map([MAX_LISTED], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(ExecError::Sql)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(ExecError::Sql)
    }

    /// Runs `undo` on the record `id` under the store's write lock and clears the
    /// record when `undo` says it is done with it; `None` when another process
    /// cleared it first.
    pub(crate) fn patch_settle<Outcome>(
        &self,
        id: &str,
        undo: impl FnOnce(&PatchRecord) -> (bool, Outcome),
    ) -> Result<Option<Outcome>, ExecError> {
        let step = self.patch_step()?;
        let Some(record) = read(&step, id).map_err(ExecError::Sql)? else {
            return Ok(None);
        };
        let (done, outcome) = undo(&record);
        if done {
            delete(&step, id).map_err(ExecError::Sql)?;
        }
        step.commit().map_err(ExecError::Sql)?;
        Ok(Some(outcome))
    }
}

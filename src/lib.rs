//! # Larry
//!
//! An agent harness that asks before it acts and accounts for every effect. The model asks for
//! a step; a person, or the product deciding for them, says yes or no; Larry runs the step in a
//! confined copy of the folder and seals a report of everything that ran. Public alpha, from
//! Logical Works Inc., under the Hippocratic License 3.0 (HL3-FULL) plus additional
//! conditions in `LICENSE`; not an open source license.
//!
//! [`embed::run`] runs one session in-process with your [`embed::Host`] answering each step and
//! the final change; the [`embed`] module has a whole example. The package and its library are
//! both `lgwks_larry`, so no rename is needed:
//!
//! ```toml
//! [dependencies]
//! lgwks_larry = { version = "0.0.5" }
//! ```
//!
//! From another language, `larry run <instruction>` is the same session over JSON lines.
//!
//! - [`embed`]: the session for another product (ADR 0241).
//! - [`runtime`] and [`contracts`]: the journaled tick and its typed algebra (spec C02, ADR 0253).
//! - [`executor`]: sessions, `larry exec`, the ledger, confinement and the sealed report.
//! - [`model`]: the model client, its routes and the wire of each provider kind.
//! - [`mcp`] and [`acp`]: the MCP server and the Agent Client Protocol agent.
//! - [`serve`]: `larry serve`, the HTTP host with per-tenant keys.
//! - [`tui`]: the terminal frontend behind bare `larry`.
//! - [`governance`], [`mutants`], [`rerank`], [`mascot`]: the repository's own gates, run by
//!   its `cargo nextest` tests, never by a consumer entry point (larry#903).
//! - [`demo`]: the effect-free DEMO fixture domain.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub mod acp;
/// Fixture identifiers, shared with the integration tests (larry#480).
#[cfg(test)]
#[path = "../tests/support/admitted.rs"]
pub(crate) mod admitted;
#[cfg(windows)]
mod console;
pub mod contracts;
pub mod demo;
mod diff_lines;
pub mod embed;
pub mod executor;
mod faults;
/// Which tests the source holds, checked against this binary (larry#1068).
#[cfg(test)]
#[path = "../tests/support/gate_reader.rs"]
mod gate_reader;
pub mod governance;
/// The one checked JSON pointer read, shared with the integration tests (larry#341).
#[cfg(test)]
#[path = "../tests/support/json_at.rs"]
pub(crate) mod json_at;
pub mod mascot;
pub mod mcp;
pub mod model;
pub mod mutants;
/// Links and names no text holds, as each platform makes them (larry#1068).
#[cfg(test)]
#[path = "../tests/support/os_names.rs"]
pub(crate) mod os_names;
mod private;
pub mod rerank;
pub mod runtime;
pub mod serve;
#[cfg(test)]
pub(crate) mod sim_error;
#[cfg(test)]
pub(crate) mod sim_lanes;
#[cfg(test)]
mod sim_lanes_tests;
#[cfg(test)]
mod stats;
pub mod tui;

/// Distinguishes the temporary files of concurrent replacements inside one process.
static REPLACE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Replaces `directory/name` with `bytes` durably: a fresh temporary sibling,
/// written and synced, a rename over the target, then a sync of `directory`, so a killed write
/// leaves the previous whole file and a power loss after the return keeps the new one (POSIX
/// `rename(2)` and `fsync(2)`: the rename lives in the directory, larry#434). A failed write
/// removes its temporary file; the error names the target, or the temporary file when it could
/// not be removed. The tracker page and the mascot files are written
/// this way. The estate owner of this primitive is logicalworks-crates#1141.
///
/// # Errors
///
/// The path and the I/O error of the step that failed.
pub fn replace_file(
    directory: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), (PathBuf, io::Error)> {
    replace_created(directory, name, bytes, |temporary| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(temporary))
    })
}

/// [`replace_file`] whose new temporary sibling `create` makes from its name. A session's edit
/// makes it through the directory descriptor it holds and gives it the file's mode, so a
/// directory swapped for a link before the rename holds nothing to rename (larry#606).
pub(crate) fn replace_created(
    directory: &Path,
    name: &str,
    bytes: &[u8],
    create: impl FnOnce(&str) -> io::Result<fs::File>,
) -> Result<(), (PathBuf, io::Error)> {
    let output = directory.join(name);
    let sequence = REPLACE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let made = format!(".{name}.{}.{sequence}.tmp", std::process::id());
    let temporary = directory.join(&made);
    let written = create(&made)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, &output));
    if let Err(cause) = written {
        // A temporary never created is clean too; only one left on disk is named.
        let path = match fs::remove_file(&temporary) {
            Ok(()) => output,
            Err(gone) if gone.kind() == io::ErrorKind::NotFound => output,
            Err(_) => temporary,
        };
        return Err((path, cause));
    }
    sync_directory(directory).map_err(|cause| (directory.to_path_buf(), cause))
}

/// Syncs `directory` itself, so the entries a rename changed in it are on the device. Windows
/// opens a directory only for backup semantics and flushes only a handle that may write.
pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    let mut options = fs::File::options();
    #[cfg(not(windows))]
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(options.write(true), BACKUP_SEMANTICS);
    options.open(directory)?.sync_all()
}

/// `FILE_FLAG_BACKUP_SEMANTICS`, which `CreateFileW` asks for to open a directory.
#[cfg(windows)]
const BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Writes `program: message` and a newline to standard error: the one diagnostic line a
/// failing program prints before its exit.
pub fn diagnose(program: &str, message: &str) -> std::io::Result<()> {
    let mut stderr = std::io::stderr().lock();
    stderr.write_all(program.as_bytes())?;
    stderr.write_all(b": ")?;
    stderr.write_all(message.as_bytes())?;
    stderr.write_all(b"\n")
}

/// The text a panic payload carries: its `&str` or `String`, else a fixed line saying it
/// carried none. The one reader of panic payloads this repository has (larry#343).
pub(crate) fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return String::from(*text);
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    String::from("non-string panic payload")
}

/// `replace_file`, the one durable replace (larry#434). Source: POSIX `rename(2)` and
/// `fsync(2)`. Requirement: the target holds the last bytes whole, no temporary sibling
/// survives, and a directory that is not there is refused with the target's path.
#[cfg(test)]
mod replace_tests {
    use std::fs;

    use super::replace_file;

    #[test]
    fn a_replace_leaves_the_last_bytes_whole_and_no_temporary()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = crate::executor::sim_tree::scratch("replace")?;
        let directory = scratch.to_path_buf();
        replace_file(&directory, "receipt.json", b"first\n").map_err(|(_, cause)| cause)?;
        replace_file(&directory, "receipt.json", b"second\n").map_err(|(_, cause)| cause)?;
        assert_eq!(fs::read(directory.join("receipt.json"))?, b"second\n");
        let names: Vec<_> = fs::read_dir(&directory)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()?;
        assert_eq!(names, ["receipt.json"], "no temporary sibling survives");
        let missing = directory.join("missing");
        let refused = replace_file(&missing, "receipt.json", b"third\n");
        assert!(
            matches!(refused, Err((ref path, _)) if path == &missing.join("receipt.json")),
            "a missing directory is refused with the target: {refused:?}"
        );
        Ok(())
    }
}

//! `larry floor`, the proof floor of one repository's delegated runs (larry#711, ADR 0215).
//!
//! `larry floor <repo>` prints the floor that binds the selected tenant there; `larry floor
//! <repo> <mutants per 100 changed lines> <percent killed> <journeys>` sets it.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::ExitCode;

use lgwks_larry::executor::{ExecError, Floor, FloorError, floor_of, process_env, set_floor};
use lgwks_macros::Error;
use lgwks_std::json::{Value, json};

use super::{Refusal, print_line, ran};

/// Why `larry floor` set or showed nothing.
#[derive(Debug, Error)]
enum FloorCli {
    /// A floor number is not UTF-8 text.
    #[error("floor: {written:?} is not text")]
    NotText {
        /// The argument as written.
        written: OsString,
    },
    /// A floor number is not a whole number.
    #[error("floor: {written:?} is not a whole number: {source}")]
    NotANumber {
        /// The argument as written.
        written: OsString,
        /// Why it did not parse.
        #[source]
        source: std::num::ParseIntError,
    },
    /// A floor number is out of its bounds.
    #[error("{0}")]
    Bounds(#[source] FloorError),
    /// The state directory, tenant, repository or store refused.
    #[error("{0}")]
    Exec(#[source] ExecError),
}

/// The whole number `argument` writes.
fn number(argument: &OsStr) -> Result<u64, FloorCli> {
    let text = argument.to_str().ok_or_else(|| FloorCli::NotText {
        written: argument.to_owned(),
    })?;
    text.parse().map_err(|source| FloorCli::NotANumber {
        written: argument.to_owned(),
        source,
    })
}

/// Prints the floor that binds the selected tenant in `repo`, `null` when none does.
fn show(repo: &Path) -> Result<(), FloorCli> {
    let read = process_env().map_err(FloorCli::Exec)?;
    let floor = match floor_of(read, repo).map_err(FloorCli::Exec)? {
        Some(floor) => floor.to_json(),
        None => Value::Null,
    };
    print_line(&json!({ "floor": floor })).map_err(FloorCli::Exec)
}

/// Sets the floor of `repo` from its three numbers and prints it.
fn set(repo: &Path, [mutants, killed, journeys]: [&OsStr; 3]) -> Result<(), FloorCli> {
    let floor = Floor::new(number(mutants)?, number(killed)?, number(journeys)?)
        .map_err(FloorCli::Bounds)?;
    let read = process_env().map_err(FloorCli::Exec)?;
    set_floor(read, repo, floor).map_err(FloorCli::Exec)?;
    print_line(&json!({ "floor": floor.to_json() })).map_err(FloorCli::Exec)
}

/// `larry floor <repo> [<mutants> <killed> <journeys>]`; any other shape is refused before
/// anything is read or written.
pub(super) fn floor_run(rest: &[OsString]) -> Result<ExitCode, Refusal> {
    match *rest {
        [ref repo] => ran("", show(Path::new(repo))),
        [ref repo, ref mutants, ref killed, ref journeys] => {
            ran("", set(Path::new(repo), [mutants, killed, journeys]))
        }
        _ => Err(Refusal::Unknown),
    }
}

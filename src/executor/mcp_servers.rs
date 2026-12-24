//! The MCP servers a person added (larry#685, larry#726, ADR 0200). `larry mcp add|list|remove`
//! keep the command that starts each in `executor.db`, per tenant.
//!
//! Only a command the person wrote is kept, and by its full path or a bare name looked up on
//! PATH: nothing is read from the folder Larry runs in, so a repository names no program.

use std::io::{self, Write};

use lgwks_macros::Error;
use lgwks_std::json;

use super::ledger::mcp::Added;
use super::{ExecError, Ledger, state_dir};
use crate::model::is_route_id;

/// Most servers one tenant holds.
const MAX_SERVERS: u32 = 16;
/// Most bytes of one server's command.
const MAX_COMMAND_BYTES: usize = 8 * 1024;
/// What a list of no servers says.
pub(super) const NONE_ADDED: &str = "no MCP servers; add one with `larry mcp add`";

/// Why an MCP server was not added, listed or removed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ServerError {
    /// The words after `larry mcp` are none of its forms.
    #[error("mcp takes: add <name> <program> [args...], list, or remove <name>")]
    Usage,
    /// The name is not 1 to 64 of `a-z`, `0-9`, `_` and `-`.
    #[error("mcp: a server name is 1 to 64 characters of a-z, 0-9, _ and -")]
    BadName,
    /// The program is a relative path, or starts with `-`.
    #[error("mcp: name the program by its full path or by a bare name on PATH: {program:?}")]
    BadProgram {
        /// The program as it was written.
        program: String,
    },
    /// The command is past its byte bound.
    #[error("mcp: the command is over 8 KiB")]
    TooLong,
    /// The tenant already has a server of this name.
    #[error("mcp: a server named {name} is already added")]
    NameInUse {
        /// The name.
        name: String,
    },
    /// The tenant holds as many servers as it may.
    #[error("mcp: 16 servers are added; remove one first")]
    Full,
    /// The tenant has no server of this name.
    #[error("mcp: no server named {name}")]
    NoSuchServer {
        /// The name.
        name: String,
    },
    /// A stored command is not a list of words.
    #[error("mcp: the stored command of {name} cannot be read; remove it and add it again")]
    Corrupt {
        /// The server whose row it is.
        name: String,
    },
    /// A command could not be written as JSON text.
    #[error("mcp: the command could not be stored: {0}")]
    Encode(#[source] json::Error),
    /// A line could not be written out.
    #[error("mcp: output unwritable: {0}")]
    Output(#[source] io::Error),
    /// The state directory or the store refused.
    #[error("{0}")]
    Exec(#[source] ExecError),
}

impl From<ExecError> for ServerError {
    fn from(cause: ExecError) -> Self {
        Self::Exec(cause)
    }
}

/// `larry mcp add|list|remove`: keeps the tenant's servers in the state directory `read`
/// names.
///
/// # Errors
///
/// [`ServerError`] names what was refused; a refused command writes nothing.
pub fn run(
    read: &impl Fn(&str) -> Option<String>,
    words: &[&str],
    out: &mut impl Write,
) -> Result<(), ServerError> {
    match *words {
        ["add", name, program, ref arguments @ ..] => add(read, name, program, arguments, out),
        ["list"] => print(read, out),
        ["remove", name] => remove(read, name, out),
        _ => Err(ServerError::Usage),
    }
}

/// The store and the tenant text of the state directory `read` names.
pub(super) fn open(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<(Ledger, String), ServerError> {
    let state = state_dir(read)?;
    let ledger = Ledger::open(&state)?;
    let (_tenant, text) = ledger.selected_tenant(&state, read)?;
    Ok((ledger, text))
}

/// Writes one line to `out` and flushes it.
fn say(out: &mut impl Write, line: &str) -> Result<(), ServerError> {
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(ServerError::Output)
}

/// Stores a new server once its name and command pass.
fn add(
    read: &impl Fn(&str) -> Option<String>,
    name: &str,
    program: &str,
    arguments: &[&str],
    out: &mut impl Write,
) -> Result<(), ServerError> {
    if !is_route_id(name) {
        return Err(ServerError::BadName);
    }
    // A relative path would name a file of whatever folder Larry happens to start in
    // (CWE-427), and a leading dash would be an option of the wrapper that starts it.
    let relative = program.contains('/') && !program.starts_with('/');
    if program.is_empty() || program.starts_with('-') || relative {
        return Err(ServerError::BadProgram {
            program: program.to_owned(),
        });
    }
    let command: Vec<&str> = std::iter::once(program)
        .chain(arguments.iter().copied())
        .collect();
    let text = json::to_string(&command).map_err(ServerError::Encode)?;
    if text.len() > MAX_COMMAND_BYTES {
        return Err(ServerError::TooLong);
    }
    let (ledger, tenant) = open(read)?;
    match ledger.add_mcp_server(&tenant, name, &text, MAX_SERVERS)? {
        Added::Written => say(out, &format!("added {name}")),
        Added::NameInUse => Err(ServerError::NameInUse {
            name: name.to_owned(),
        }),
        Added::Full => Err(ServerError::Full),
    }
}

/// Removes one server.
fn remove(
    read: &impl Fn(&str) -> Option<String>,
    name: &str,
    out: &mut impl Write,
) -> Result<(), ServerError> {
    let (ledger, tenant) = open(read)?;
    if ledger.remove_mcp_server(&tenant, name)? {
        say(out, &format!("removed {name}"))
    } else {
        Err(ServerError::NoSuchServer {
            name: name.escape_debug().to_string(),
        })
    }
}

/// Prints each server and the command that starts it, one a line.
fn print(read: &impl Fn(&str) -> Option<String>, out: &mut impl Write) -> Result<(), ServerError> {
    let (ledger, tenant) = open(read)?;
    let servers = stored(&ledger, &tenant)?;
    if servers.is_empty() {
        return say(out, NONE_ADDED);
    }
    for (name, command) in servers {
        let words: Vec<String> = command
            .iter()
            .map(|word| word.escape_debug().to_string())
            .collect();
        say(out, &format!("{name}\t{}", words.join(" ")))?;
    }
    Ok(())
}

/// `tenant`'s servers and their commands, in name order.
pub(super) fn stored(
    ledger: &Ledger,
    tenant: &str,
) -> Result<Vec<(String, Vec<String>)>, ServerError> {
    ledger
        .mcp_servers(tenant, MAX_SERVERS)?
        .into_iter()
        .map(|(name, text)| match json::from_str::<Vec<String>>(&text) {
            Ok(command) => Ok((name, command)),
            Err(_cause) => Err(ServerError::Corrupt { name }),
        })
        .collect()
}

#[cfg(all(test, unix))]
#[path = "sim_mcp_servers.rs"]
mod sim;
